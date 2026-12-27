//! A sealed environment's own window, in a process of its own (ENV-030).
//!
//! While the environment is locked the window holds nothing of it: its band
//! and what unlocks it (ENV-033). Once it is unlocked the window is a
//! workspace on the environment's gateway, and a lock ends the process, with
//! everything that was read, for a new one in its place.
use super::{Band, Seal, unlock};
use crate::app::Workspace;
use crate::gateway::{Failure, Gateway};
use crate::theme;
use crate::ui::{self, Colors};
use crate::vault::{Broker, Vault};
use a206_core::{ErrorReport, Id, Settings};
use a206_runtime::environments::{self, Claim, INPUT_EVERY};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::component::{TitleBar, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, DispatchPhase, Entity, MouseDownEvent, ScrollEvent, Subscription,
    Window, canvas, div,
};
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Instant;

/// What the window does beyond itself.
pub trait Outside {
    /// The gateway of the environment, once that is unlocked.
    fn gateway(&self, seal: Seal, cx: &mut App) -> Entity<Gateway>;
    /// Be the one window of the environment, if that can be known by now.
    fn claim(&self, window: &Window, cx: &mut Context<EnvironmentWindow>);
    /// End this window, for a new one in its place.
    fn reopen(&self);
}

/// The window of environment `id` of the profile at `main_root`.
struct Process {
    main_root: PathBuf,
    id: Id,
    claim: RefCell<Option<Claim>>,
}

impl Outside for Process {
    fn gateway(&self, seal: Seal, cx: &mut App) -> Entity<Gateway> {
        cx.new(|cx| Gateway::sealed(seal, &self.main_root, cx))
    }

    fn claim(&self, window: &Window, cx: &mut Context<EnvironmentWindow>) {
        if self.claim.borrow().is_some() {
            return;
        }
        let (sender, mut raised) = tokio::sync::mpsc::unbounded_channel();
        let raise = move || {
            // Nobody listens any more once the window closed.
            sender.send(()).ok();
        };
        match Claim::new(&self.main_root, self.id, raise) {
            Ok(Some(claim)) => *self.claim.borrow_mut() = Some(claim),
            // Another one opened meanwhile.
            Ok(None) => cx.quit(),
            // It cannot tell others of itself; it still shows the
            // environment.
            Err(error) => tracing::debug!(%error, "the window is not known to others"),
        }
        cx.spawn_in(window, async move |_, cx| {
            while raised.recv().await.is_some() {
                let shown = cx.update(|window, cx| {
                    cx.activate(true);
                    window.activate_window();
                });
                if shown.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn reopen(&self) {
        // The new window must not take this one for the environment's.
        self.claim.borrow_mut().take();
        environments::reopen()
    }
}

pub struct EnvironmentWindow {
    seal: Seal,
    outside: Box<dyn Outside>,
    /// The environment, while it is unlocked.
    inside: Option<Entity<Workspace>>,
    /// The dialog that unlocks it opened by itself already, or shall not.
    asked: bool,
    /// The user wants it unlocked once the main vault is.
    wanted: bool,
    /// It is being unlocked.
    busy: bool,
    /// Why it was not.
    failure: Option<ErrorReport>,
    /// When the main vault last heard of the user.
    heard: Option<Instant>,
    titled: String,
    _hears: [Subscription; 2],
}

impl EnvironmentWindow {
    /// The window of environment `id` of the profile at `main_root`, in place
    /// of one that a lock ended if `after_lock` is set.
    pub fn open(
        main_root: PathBuf,
        id: Id,
        after_lock: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let main = Broker::open(main_root.clone());
        let process = Process {
            main_root,
            id,
            claim: RefCell::new(None),
        };
        Self::new(main, id, process, after_lock, window, cx)
    }

    /// The window of environment `id`, whose key the vault `main` holds. After
    /// a lock it asks for nothing by itself: the user may be busy elsewhere.
    pub fn new(
        main: Broker,
        id: Id,
        outside: impl Outside + 'static,
        after_lock: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        theme::apply(
            theme::from_settings(&Settings::default(), window.appearance()),
            Some(window),
            cx,
        );
        outside.claim(window, cx);
        let nothing = cx.new(|_| Gateway::none(main));
        let main = cx.new(|cx| Vault::new(nothing, cx));
        let hears = [
            cx.observe_in(&main, window, |this, _, window, cx| this.follow(window, cx)),
            {
                let this = cx.weak_entity();
                cx.intercept_keystrokes(move |_, _, cx| {
                    this.update(cx, |this, cx| this.hear(cx)).ok();
                })
            },
        ];
        let mut this = Self {
            seal: Seal { main, id },
            outside: Box::new(outside),
            inside: None,
            asked: after_lock,
            wanted: false,
            busy: false,
            failure: None,
            heard: None,
            titled: String::new(),
            _hears: hears,
        };
        this.follow_title(window, cx);
        this
    }

    /// The environment, while it is unlocked.
    #[cfg(test)]
    pub fn inside(&self) -> Option<&Entity<Workspace>> {
        self.inside.as_ref()
    }

    /// Follow what the main vault says of the environment. Anything but that
    /// it is unlocked counts as a lock: its key may be gone.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let unlocked = self.seal.state(cx).is_some_and(|state| state.unlocked);
        let main = self.seal.main.read(cx);
        let (known, open) = (main.status.is_some(), main.is_unlocked());
        if self.inside.is_some() {
            if !unlocked {
                window.close_all_dialogs(cx);
                self.inside = None;
                self.outside.reopen();
            }
        } else if unlocked && !self.busy {
            self.show(window, cx);
        } else if known && !window.has_active_dialog(cx) && (!self.asked || self.wanted && open) {
            self.asked = true;
            self.unlock(window, cx);
        }
        self.follow_title(window, cx);
        cx.notify();
    }

    fn follow_title(&mut self, window: &mut Window, cx: &App) {
        // A workspace names the window itself.
        let title = super::window_title(self.seal.state(cx));
        if self.inside.is_none() && self.titled != title {
            window.set_window_title(&title);
            self.titled = title;
        }
    }

    /// Show the unlocked environment.
    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.outside.claim(window, cx);
        window.close_all_dialogs(cx);
        let gateway = self.outside.gateway(self.seal.clone(), cx);
        if let Some(report) = self.failure.take() {
            gateway.update(cx, |gateway, _| {
                let doing = "Unlocking the environment".to_owned();
                gateway.failure = Some(Failure { doing, report });
            });
        }
        self.inside = Some(cx.new(|cx| Workspace::new(gateway, window, cx)));
    }

    /// Have the user unlock the environment, and the main vault before if
    /// that is locked.
    fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let main = self.seal.main.clone();
        if self.busy || main.read(cx).status.is_none() {
            return;
        }
        if !main.read(cx).is_unlocked() {
            self.wanted = true;
            let why = Some("It holds the key of this environment.");
            crate::vault::unlock::open(&main, why, window, cx);
            return;
        }
        self.wanted = false;
        self.busy = true;
        self.failure = None;
        let (vault, id) = (main.downgrade(), self.seal.id);
        cx.spawn_in(window, async move |this, cx| {
            let unlocked = unlock(&vault, id, cx).await;
            this.update(cx, |this, cx| {
                this.busy = false;
                this.failure = unlocked.and_then(Result::err);
                cx.notify();
            })
            .ok();
            vault.update(cx, Vault::look).ok();
        })
        .detach();
        cx.notify();
    }

    /// The user typed, clicked or scrolled: the time until the environment
    /// locks starts again (ENV-021).
    fn hear(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let lately = |heard: Instant| now.duration_since(heard) < INPUT_EVERY;
        if self.inside.is_none() || self.heard.is_some_and(lately) {
            return;
        }
        self.heard = Some(now);
        self.seal.stay(cx);
    }

    /// Hears the mouse wherever it is in the window, over dialogs too.
    fn ears(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let listen = move |window: &mut Window| {
            let (clicked, scrolled) = (this.clone(), this);
            window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    clicked.update(cx, |this, cx| this.hear(cx)).ok();
                }
            });
            window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    scrolled.update(cx, |this, cx| this.hear(cx)).ok();
                }
            });
        };
        canvas(|_, _, _| {}, move |_, (), window, _| listen(window)).absolute()
    }

    /// The window of a locked environment.
    fn locked(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let state = self.seal.state(cx);
        let main = self.seal.main.read(cx);
        let band = Band::of(state);
        let shades = band.shades(&c);
        let gone = matches!(&main.environments, Some(Ok(_))) && state.is_none();
        let title = match state {
            _ if gone => "This environment was deleted".to_owned(),
            Some(state) => format!("{} is locked", state.record.draft.name),
            // Only the main vault knows even its name.
            None => "This environment is locked".to_owned(),
        };
        let unread = match &main.environments {
            Some(Err(report)) => Some(report),
            _ => main.failure.as_ref(),
        };
        let problems = [
            self.failure
                .as_ref()
                .map(|report| ui::problem("Not unlocked", report, cx)),
            unread.map(|report| ui::problem("The vault did not answer", report, cx)),
        ];
        let ready = main.status.is_some() && !self.busy;
        let unlocks = cx.listener(|this, _, window, cx| this.unlock(window, cx));
        let label = if self.busy {
            "Unlocking…"
        } else {
            "Unlock…"
        };
        let button = ui::button("locked", label, ButtonVariant::Primary, ready, unlocks);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c.canvas)
            .text_color(c.text)
            .child(
                TitleBar::new()
                    .bg(shades.fill)
                    .border_color(c.border_subtle)
                    .text_color(shades.text)
                    .child(band.name(cx)),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .p_6()
                    .child(
                        Icon::new("environment-locked", IconName::Lock)
                            .size(IconSize::Lg)
                            .color(shades.text)
                            .decorative(),
                    )
                    .child(div().text_lg().child(title))
                    .children((!gone).then_some(button))
                    .children(problems.into_iter().flatten()),
            )
            .into_any_element()
    }
}

impl Render for EnvironmentWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = match &self.inside {
            Some(inside) => inside.clone().into_any_element(),
            None => self.locked(cx),
        };
        div()
            .size_full()
            .relative()
            .font_family(gpui_kit::component::Theme::global(cx).font_family.clone())
            .child(shown)
            .child(self.ears(cx))
    }
}
