//! The workspace: the rail on the left, the list beside Chat and Settings,
//! and the page that is open.
use crate::act::{Act, Now};
use crate::chat::{ChatArea, Drafts};
use crate::environments::{self, Band};
use crate::gateway::{Failure, Gateway, Link};
use crate::gateways;
use crate::layout::{self, Column};
use crate::pages::{Pages, Shell};
use crate::places::{Place, RAIL, Section};
use crate::settings::SettingsArea;
use crate::theme;
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use crate::vault::{Vault, pair};
use crate::{act, menu, search, start};
use a206_core::{ErrorKind, ErrorReport, Id};
use future_css_gpui::IconName;
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{Sizable as _, TitleBar, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Entity, Hsla, Image, ImageFormat, MouseButton,
    SharedString, Subscription, Window, WindowAppearance, div, img, px,
};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How often the window is drawn again for the ages it shows.
const AGE_REFRESH: Duration = Duration::from_secs(30);

/// The Agent 206 brand mark, decoded once for the title bar.
pub fn app_icon() -> Arc<Image> {
    static ICON: OnceLock<Arc<Image>> = OnceLock::new();
    ICON.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../ui/assets/agent206.png").to_vec(),
        ))
    })
    .clone()
}

/// The colors of the title bar.
#[derive(Clone, Copy)]
pub struct Bar {
    pub fill: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub hover: Hsla,
}

impl Bar {
    fn of(c: &Colors) -> Self {
        Self {
            fill: c.chrome,
            text: c.chrome_text,
            muted: c.chrome_muted,
            hover: c.chrome_hover,
        }
    }
}

/// The open window.
pub struct Workspace {
    pub shell: Shell,
    /// The gateway process the user was asked to let use the vault, or that
    /// could use it already.
    asked_for: Option<u32>,
    /// Get started opened by itself already.
    started: bool,
    pub place: Place,
    /// The title the window has.
    titled: String,
    /// What the system's menu bar shows.
    menus: Option<Now>,
    pub(crate) chat: Entity<ChatArea>,
    settings: Entity<SettingsArea>,
    pages: Entity<Pages>,
    themed: Option<(theme::Saved, WindowAppearance)>,
    /// The outdated/replaced running gateway `(target, pid, build, executable_replaced)`
    /// the user dismissed the notice for.
    dismissed_outdated: Option<(String, u32, Option<String>, bool)>,
    /// Inline second-step confirmation before interrupting active work with
    /// Restart now, scoped to `(target, pid, build, draining)` so transitions
    /// never leave a stale destructive confirm button armed.
    confirm_restart_now: Option<(String, u32, Option<String>, bool)>,
    /// What was written and not sent on each gateway shown before.
    drafts: HashMap<String, Drafts>,
    /// What the window hears from its gateway and vault.
    _hears: [Subscription; 2],
}

impl Workspace {
    pub fn new(gateway: Entity<Gateway>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // How long ago things happened goes stale by itself.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGE_REFRESH).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.observe_window_appearance(window, |this, window, cx| {
            this.follow_theme(window, cx);
        })
        .detach();
        // The user may come back from adding a key in a terminal.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.shell.vault.update(cx, Vault::read_credentials);
            }
        })
        .detach();
        menu::register(window, cx);
        let mut workspace = Self::on(gateway, None, window, cx);
        workspace.follow_theme(window, cx);
        workspace.follow_title(window, cx);
        workspace
    }

    /// Everything the window shows of `gateway`, in the theme it has.
    fn on(
        gateway: Entity<Gateway>,
        themed: Option<(theme::Saved, WindowAppearance)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let vault = cx.new(|cx| Vault::new(gateway.clone(), cx));
        let shell = Shell {
            gateway: gateway.clone(),
            vault: vault.clone(),
            workspace: cx.entity().downgrade(),
        };
        let hears = [
            cx.observe_in(&gateway, window, |this, _, window, cx| {
                this.follow_theme(window, cx);
                this.follow_setup(window, cx);
                this.follow_vault(window, cx);
                this.sync_restart_confirmation(cx);
                this.follow_title(window, cx);
                cx.notify();
            }),
            cx.observe_in(&vault, window, |this, _, window, cx| {
                this.follow_vault(window, cx);
                // What waits for the user in it counts on the rail.
                cx.notify();
            }),
        ];
        // The band shows how long the environment stays unlocked.
        if let Some(seal) = &gateway.read(cx).seal {
            let main = seal.main.clone();
            cx.observe(&main, |_, _, cx| cx.notify()).detach();
        }
        // Nothing works before a gateway is chosen. One the profile lacks is
        // no reason to choose again.
        let state = gateway.read(cx);
        if let Link::NotSetUp(problem) = &state.link
            && state.known.is_empty()
        {
            let (shell, problem) = (shell.clone(), problem.clone());
            window.defer(cx, move |window, cx| {
                gateways::first(&shell, problem, window, cx);
            });
        }
        Self {
            shell: shell.clone(),
            asked_for: None,
            started: false,
            place: Place::Home,
            titled: String::new(),
            menus: None,
            chat: cx.new(|cx| ChatArea::new(shell.clone(), window, cx)),
            settings: cx.new(|cx| SettingsArea::new(shell.clone(), cx)),
            pages: cx.new(|cx| Pages::new(shell, cx)),
            themed,
            dismissed_outdated: None,
            confirm_restart_now: None,
            drafts: HashMap::new(),
            _hears: hears,
        }
    }

    /// Show the profile's gateway `name` from now on, at `place`. Nothing of
    /// the gateway before stays but unsent messages, which come back with it:
    /// what a page read or a form holds was its.
    pub fn switch(
        &mut self,
        name: &str,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let leaves = self.shell.gateway.read(cx).may_leave();
        let next = match leaves.and_then(|()| crate::gateway::reach(&self.shell.gateway, name, cx))
        {
            Ok(next) => next,
            Err(report) => {
                self.shell.gateway.update(cx, |gateway, cx| {
                    gateway.failure = Some(Failure {
                        doing: format!("Switching to {name}"),
                        report,
                    });
                    cx.notify();
                });
                return;
            }
        };
        window.close_all_dialogs(cx);
        let mut drafts = std::mem::take(&mut self.drafts);
        if let Some(left) = self.shell.gateway.read(cx).name.clone() {
            drafts.insert(left, self.chat.read(cx).drafts(cx));
        }
        *self = Self::on(next, self.themed.take(), window, cx);
        if let Some(kept) = drafts.remove(name) {
            self.chat.update(cx, |chat, _| chat.keep(kept));
        }
        self.drafts = drafts;
        self.open(place, window, cx);
        self.follow_theme(window, cx);
    }

    /// Apply the gateway's saved theme when it or the system appearance
    /// changed: on the first snapshot, after a save, or when an agent
    /// changed it.
    fn follow_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.read(cx);
        let loaded = gateway.loaded;
        if !loaded && self.themed.is_some() {
            return;
        }
        let saved = theme::Saved::of(gateway.settings());
        let appearance = window.appearance();
        let chosen = theme::from_settings(gateway.settings(), appearance);
        let key = (saved, appearance);
        if self.themed.as_ref() == Some(&key) {
            return;
        }
        theme::apply(chosen, Some(window), cx);
        self.themed = loaded.then_some(key);
        cx.notify();
    }

    /// A gateway with nothing to answer with yet shows what it needs, once.
    fn follow_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let needed = start::needed(self.shell.gateway.read(cx));
        // Not over something the user is doing.
        if self.started || !needed || window.has_active_dialog(cx) {
            return;
        }
        self.started = true;
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| start::open(&shell, window, cx));
    }

    /// A gateway that starts again cannot use the vault until it is paired:
    /// ask for that once. When it loses the vault later, the user locked it.
    fn follow_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gateway = self.shell.gateway.read(cx);
        // An environment's gateway gets its vault as it is unlocked.
        if gateway.is_sealed() {
            return;
        }
        let running = pair::running(gateway);
        if let Some(info) = running.filter(|info| info.vault_paired == Some(true)) {
            self.asked_for = Some(info.pid);
            return;
        }
        let need = pair::need(gateway, self.shell.vault.read(cx).status.as_ref());
        let Some((pid, need)) = need.filter(|(pid, _)| self.asked_for != Some(*pid)) else {
            return;
        };
        // Not over something the user is doing.
        if window.has_active_dialog(cx) {
            return;
        }
        self.asked_for = Some(pid);
        let vault = self.shell.vault.clone();
        window.defer(cx, move |window, cx| pair::ask(&vault, &need, window, cx));
    }

    /// Open `place`, if this window has it.
    pub fn open(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if !place.is_in(self.shell.gateway.read(cx).is_sealed()) {
            let page = match place {
                Place::Settings(section) => section.label(),
                place => place.label(),
            };
            self.shell.gateway.update(cx, |gateway, cx| {
                gateway.failure = Some(Failure {
                    doing: format!("Opening {page}"),
                    report: ErrorReport::new(
                        ErrorKind::Unavailable,
                        "a sealed environment does not have this page",
                    ),
                });
                cx.notify();
            });
            return;
        }
        self.place = place;
        match place {
            Place::Chat(id) => self.chat.update(cx, |chat, cx| chat.open(id, window, cx)),
            Place::Settings(section) => {
                self.settings
                    .update(cx, |settings, cx| settings.open(section, cx));
            }
            place => self
                .pages
                .update(cx, |pages, cx| pages.open(place, window, cx)),
        }
        self.follow_title(window, cx);
        cx.notify();
    }

    /// The current page's title for the title bar and OS window title.
    fn page_title(&self, cx: &App) -> String {
        match self.place {
            Place::Settings(section) => format!("Settings — {}", section.label()),
            Place::Chat(id) => {
                let open = id.or_else(|| self.chat.read(cx).open_id());
                open.and_then(|id| self.shell.gateway.read(cx).snapshot.thread(id))
                    .map(|thread| thread.title.trim())
                    .filter(|title| !title.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| "Chat".to_owned())
            }
            place => place.label().to_owned(),
        }
    }

    /// Name the open page, and the gateway when the profile has several, in
    /// the window's title.
    fn follow_title(&mut self, window: &mut Window, cx: &App) {
        let gateway = self.shell.gateway.read(cx);
        let title = match (&gateway.seal, gateway.label()) {
            // The system's lists of windows learn nothing of its content.
            (Some(seal), _) => environments::window_title(seal.state(cx)),
            (None, Some(name)) => format!("Agent 206 — {} ({name})", self.page_title(cx)),
            (None, None) => format!("Agent 206 — {}", self.page_title(cx)),
        };
        if self.titled != title {
            window.set_window_title(&title);
            self.titled = title;
        }
    }

    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let gateway = &self.shell.gateway;
        let seal = gateway.read(cx).seal.clone();
        let band = seal.as_ref().map(|seal| Band::of(seal.state(cx)));
        let shades = band.as_ref().map_or_else(|| Bar::of(&c), |b| b.shades(&c));
        let toggle_label = if layout::sidebar_open(cx) {
            "Collapse sidebar"
        } else {
            "Expand sidebar"
        };
        let subtitle = self.page_title(cx);
        let warning = band.as_ref().and_then(|band| band.warning.clone());
        let warns = warning.is_some();
        TitleBar::new()
            .bg(shades.fill)
            .border_color(c.border_subtle)
            .text_color(shades.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    // macOS shows the menus in its own menu bar.
                    .when(cfg!(not(target_os = "macos")), |bar| {
                        bar.child(self.menu_button(shades, cx))
                    })
                    .child(
                        div()
                            .id("toggle-sidebar")
                            .debug_selector(|| "Toggle sidebar".to_owned())
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded_md()
                            .pressable(cx)
                            .text_color(shades.text)
                            .hover(move |el| el.bg(shades.hover))
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                layout::toggle_sidebar(cx);
                                cx.notify();
                            }))
                            .child(
                                Icon::new("toggle-sidebar-icon", IconName::Sidebar)
                                    .size(IconSize::Sm)
                                    .label(crate::ui::name(toggle_label)),
                            ),
                    )
                    .child(
                        img(app_icon())
                            .id("app-icon")
                            .size(px(18.))
                            .rounded(px(4.))
                            .flex_none(),
                    )
                    .child(match &band {
                        Some(band) => band.name(cx).into_any_element(),
                        None => div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_sm()
                            .flex_none()
                            .child("Agent 206")
                            .into_any_element(),
                    })
                    .child(div().text_sm().text_color(shades.muted).child("—"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(shades.muted)
                            .truncate()
                            .child(warning.unwrap_or(subtitle)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .mr_2()
                    .children((!warns).then(|| self.search_button(shades, cx)))
                    .children(seal.map(|seal| environments::controls(&seal, gateway, warns))),
            )
    }

    /// Opens every menu the system's menu bar has on macOS.
    fn menu_button(&self, shades: Bar, cx: &mut Context<Self>) -> AnyElement {
        let (shell, workspace) = (self.shell.clone(), cx.entity().downgrade());
        let icon = Icon::new("app-menu-icon", IconName::Menu)
            .size(IconSize::Sm)
            .color(shades.text)
            .decorative();
        let button = KitButton::new("app-menu")
            .ghost()
            .small()
            .child(icon)
            .accessibility_label("Menu")
            .dropdown_menu(move |menu, window, cx| {
                match workspace.read_with(cx, |workspace, cx| workspace.now(cx)) {
                    Ok(now) => menu::fill(menu, &shell, &now, window, cx),
                    Err(_) => menu,
                }
            });
        ui::marked("Menu", button)
    }

    /// Opens the search dialog, and shows the keys that do.
    fn search_button(&self, shades: Bar, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = Colors::of(cx);
        div()
            .id("open-search")
            .debug_selector(|| "Open search".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(24.))
            .w(px(200.))
            .rounded_md()
            .border_1()
            .border_color(c.border_subtle)
            .text_xs()
            .text_color(shades.muted)
            .pressable(cx)
            .hover(move |el| el.bg(shades.hover))
            // The bar would move the window.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.act(Act::Search, window, cx);
            }))
            .child(
                Icon::new("open-search-icon", IconName::Search)
                    .size(IconSize::Sm)
                    .color(shades.muted)
                    .decorative(),
            )
            .child(div().flex_1().child("Search"))
            .children(menu::keys(&Act::Search))
    }

    /// Keep the system's menu bar as things stand.
    fn follow_menus(&mut self, cx: &App) {
        if cfg!(not(target_os = "macos")) {
            return;
        }
        let now = self.now(cx);
        if self.menus.as_ref() != Some(&now) {
            menu::show(&now, cx);
            self.menus = Some(now);
        }
    }

    /// The conversation on the page.
    fn talk(&self, cx: &App) -> Option<Id> {
        match self.place {
            Place::Chat(_) => self.chat.read(cx).open_id(),
            _ => None,
        }
    }

    /// What can be done from here.
    pub fn now(&self, cx: &App) -> Now {
        Now::of(&self.shell, self.talk(cx), layout::sidebar_open(cx), cx)
    }

    /// Do `act`, if it can be done now. A dialog that is open comes first.
    pub fn act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.now(cx);
        if window.has_active_dialog(cx) || !now.allows(&act) {
            return;
        }
        match act {
            Act::Search => search::open(&self.shell, now, self.place, self.talk(cx), window, cx),
            Act::ToggleSidebar => {
                layout::toggle_sidebar(cx);
                cx.notify();
            }
            act => act::perform(&self.shell, act, self.talk(cx), window, cx),
        }
    }

    /// Show `message` of the conversation `thread`.
    pub fn reveal(&mut self, thread: Id, message: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.open(Place::Chat(Some(thread)), window, cx);
        self.chat.update(cx, |chat, cx| chat.reveal(message, cx));
    }

    /// Open conversation `thread`, which was just made, and send it `text`.
    pub fn say(&mut self, thread: Id, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open(Place::Chat(Some(thread)), window, cx);
        if !text.is_empty() {
            self.chat
                .update(cx, |chat, cx| chat.say(thread, text, window, cx));
        }
    }

    /// Open the form for a new agent on the Agents page.
    pub fn new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open(Place::Agents, window, cx);
        self.pages
            .update(cx, |pages, cx| pages.new_agent(window, cx));
    }

    /// The message search led to in the open conversation.
    #[cfg(test)]
    pub fn found(&self, cx: &App) -> Option<Id> {
        self.chat.read(cx).found(cx)
    }

    /// Show the agent `id` on the Agents page.
    pub fn show_agent(&mut self, id: String, cx: &mut Context<Self>) {
        self.pages.update(cx, |pages, cx| pages.show_agent(id, cx));
    }

    fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let narrow = !layout::sidebar_open(cx);
        let shown = self.place;
        let sealed = self.shell.gateway.read(cx).is_sealed();
        let mut rail = div()
            .id("rail")
            .debug_selector(|| "sidebar".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .size_full()
            .bg(c.chrome)
            .text_color(c.chrome_text)
            .border_r_1()
            .border_color(c.border_subtle)
            .py_2()
            .overflow_y_scroll();
        for group in RAIL.iter() {
            if let Some(heading) = group.heading {
                rail = rail.child(if narrow {
                    div()
                        .mx_3()
                        .my_2()
                        .h(px(1.))
                        .bg(c.border_subtle)
                        .into_any_element()
                } else {
                    div()
                        .px_4()
                        .pt_3()
                        .pb_1()
                        .text_xs()
                        .text_color(c.chrome_muted)
                        .child(heading.to_uppercase())
                        .into_any_element()
                });
            }
            for place in group.places.iter().filter(|place| place.is_in(sealed)) {
                rail = rail.child(self.rail_entry(*place, shown, narrow, cx));
            }
        }
        let rail = rail
            .child(div().flex_1())
            .child(self.rail_entry(Place::Settings(Section::General), shown, narrow, cx))
            .child(self.gateway_badge(narrow, cx));
        layout::column(Column::Sidebar, rail)
    }

    fn rail_entry(
        &self,
        place: Place,
        shown: Place,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = Colors::of(cx);
        let current = place.is_current(shown);
        let badge = self.rail_badge(place, cx);
        let (badge_fill, badge_text) = if place == Place::Running {
            (c.info, c.on_info)
        } else {
            (c.warning, c.on_warning)
        };
        div()
            .id(SharedString::from(format!("nav-{}", place.label())))
            .flex()
            .items_center()
            .gap_3()
            .mx_2()
            .px(px(10.))
            .h(px(32.))
            .rounded_md()
            .pressable(cx)
            .text_sm()
            .relative()
            .when(current, |row| {
                // Some designs paint the selection like the rail; the bar
                // marks it in all of them.
                row.bg(c.nav_selected)
                    .text_color(c.nav_selected_text)
                    .child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(7.))
                            .bottom(px(7.))
                            .w(px(3.))
                            .rounded_full()
                            .bg(c.nav_selected_text),
                    )
            })
            .when(!current, |row| {
                row.text_color(c.chrome_text)
                    .hover(|row| row.bg(c.chrome_hover))
            })
            .child(
                Icon::new(
                    SharedString::from(format!("nav-icon-{}", place.label())),
                    place.icon(),
                )
                .size(IconSize::Sm)
                .label(crate::ui::name(place.label())),
            )
            .when(!narrow, |row| {
                row.child(div().flex_1().child(place.label()))
            })
            .when_some(badge, |row, badge| {
                if narrow {
                    row.child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .right(px(4.))
                            .size(px(8.))
                            .rounded_full()
                            .bg(badge_fill),
                    )
                } else {
                    row.child(
                        div()
                            .px_1p5()
                            .rounded_full()
                            .bg(badge_fill)
                            .text_color(badge_text)
                            .text_xs()
                            .child(badge.to_string()),
                    )
                }
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let target = match place {
                    Place::Chat(_) => Place::Chat(this.chat.read(cx).open_id()),
                    other => other,
                };
                this.open(target, window, cx);
            }))
            .into_any_element()
    }

    /// How many things on the page wait for the user, for the rail.
    fn rail_badge(&self, place: Place, cx: &App) -> Option<usize> {
        let snapshot = &self.shell.gateway.read(cx).snapshot;
        let n = match place {
            Place::Inbox => self.shell.waiting(cx),
            Place::Running => snapshot
                .threads
                .iter()
                .filter(|t| t.state.is_active())
                .count(),
            _ => 0,
        };
        (n > 0).then_some(n)
    }

    fn gateway_badge(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let gateway = self.shell.gateway.read(cx);
        let tone = link_tone(&gateway.link);
        let status = gateway.link.label();
        let sealed = gateway.is_sealed();
        let name = gateway.label().map(str::to_owned);
        let words = match &name {
            Some(name) => format!("{name}: {}", status.to_lowercase()),
            None => format!("Gateway {}", status.to_lowercase()),
        };
        div()
            .id("gateway-status")
            .mx_2()
            .mt_1()
            .px_2()
            .h(px(32.))
            .flex()
            .items_center()
            .gap_2()
            .rounded_md()
            .bg(tone.subtle(&c))
            .text_color(tone.text(&c))
            .text_xs()
            .child(
                div()
                    .flex_none()
                    .size(px(9.))
                    .ml(px(3.))
                    .rounded_full()
                    .bg(tone.fill(&c)),
            )
            .when(!narrow, |row| {
                row.child(div().flex_1().truncate().child(words))
            })
            // Which gateway it is stays in sight.
            .when_some(name.filter(|_| narrow), |row, name| {
                row.flex_col()
                    .justify_center()
                    .gap_1()
                    .h(px(44.))
                    .px_0p5()
                    .child(div().max_w_full().truncate().child(name))
            })
            // An environment's gateway has nothing to set.
            .when(!sealed, |row| {
                row.pressable(cx)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open(Place::Settings(Section::Gateway), window, cx);
                    }))
            })
    }

    /// Clear an armed Restart-now confirmation if active work cleared or the
    /// gateway target, process, build, or draining state changed.
    fn sync_restart_confirmation(&mut self, cx: &App) {
        if self.confirm_restart_now.is_none() {
            return;
        }
        let current = self.restart_confirmation_key(cx);
        if self.confirm_restart_now != current {
            self.confirm_restart_now = None;
        }
    }

    fn restart_confirmation_key(&self, cx: &App) -> Option<(String, u32, Option<String>, bool)> {
        let gateway = self.shell.gateway.read(cx);
        let report = gateway.report.as_ref()?;
        let info = pair::running(gateway)?;
        if info.active_work() == 0 {
            return None;
        }
        let draining = report.pending_restart || info.accepting_work == Some(false);
        Some((
            report.target.clone(),
            info.pid,
            info.build.clone(),
            draining,
        ))
    }

    fn gateway_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = Colors::of(cx);
        let gateway = self.shell.gateway.read(cx);
        if gateway.is_sealed() {
            let gone = matches!(gateway.link, Link::Stopped | Link::Offline(_));
            return gone.then(|| environments::gateway_gone(cx));
        }
        let report = gateway.report.as_ref()?;
        let info = pair::running(gateway)?;
        let pending = report.pending_restart;
        let draining = pending || info.accepting_work == Some(false);
        let busy = gateway.busy.is_some();
        let active = info.active_work();
        let work = active_work_label(
            info.active_runs,
            info.active_downloads,
            info.active_background,
        );
        let confirm_key = (
            report.target.clone(),
            info.pid,
            info.build.clone(),
            draining,
        );
        let confirming = active > 0 && self.confirm_restart_now.as_ref() == Some(&confirm_key);
        let gateway_entity = self.shell.gateway.clone();

        if draining {
            let message = if active > 0 {
                if pending {
                    format!(
                        "Draining gateway for restart — waiting for {work} to finish. New work is paused."
                    )
                } else {
                    format!("New work is paused while {work} finishes.")
                }
            } else if pending {
                "Background work finished; restarting gateway…".to_owned()
            } else {
                "Gateway is draining and not accepting new work.".to_owned()
            };
            let mut actions = div().flex().flex_wrap().items_center().gap_2();

            if !pending && active > 0 {
                let gw = gateway_entity.clone();
                actions = actions.child(crate::ui::button(
                    "draining-restart-when-idle",
                    "Restart when idle",
                    future_css_gpui::components::ButtonVariant::Primary,
                    !busy,
                    cx.listener(move |this, _, _, cx| {
                        this.confirm_restart_now = None;
                        gw.update(cx, |gateway, cx| {
                            gateway.control(a206_core::GatewayAction::RestartWhenIdle, cx);
                        });
                    }),
                ));
            }
            if active == 0 {
                // When a graceful restart is already pending and work hit zero,
                // the drain watcher is already restarting the gateway — do not
                // offer a second unconditional Restart that could race and
                // restart the replacement process.
                if !pending {
                    let gw = gateway_entity.clone();
                    actions = actions.child(crate::ui::button(
                        "draining-restart-now",
                        "Restart now",
                        future_css_gpui::components::ButtonVariant::Primary,
                        !busy,
                        cx.listener(move |this, _, _, cx| {
                            this.confirm_restart_now = None;
                            gw.update(cx, |gateway, cx| {
                                gateway.control(a206_core::GatewayAction::Restart, cx);
                            });
                        }),
                    ));
                }
            } else if confirming {
                let gw = gateway_entity.clone();
                actions = actions
                    .child(crate::ui::button(
                        "draining-confirm-restart-now",
                        "Confirm restart (interrupts work)",
                        future_css_gpui::components::ButtonVariant::Danger,
                        !busy,
                        cx.listener(move |this, _, _, cx| {
                            this.confirm_restart_now = None;
                            gw.update(cx, |gateway, cx| {
                                gateway.control(a206_core::GatewayAction::Restart, cx);
                            });
                        }),
                    ))
                    .child(crate::ui::button(
                        "draining-keep-waiting",
                        "Keep waiting",
                        future_css_gpui::components::ButtonVariant::Ghost,
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.confirm_restart_now = None;
                            cx.notify();
                        }),
                    ));
            } else {
                let arm_key = confirm_key.clone();
                actions = actions.child(crate::ui::button(
                    "draining-restart-now",
                    "Restart now",
                    future_css_gpui::components::ButtonVariant::Secondary,
                    !busy,
                    cx.listener(move |this, _, _, cx| {
                        this.confirm_restart_now = Some(arm_key.clone());
                        cx.notify();
                    }),
                ));
            }
            let cancel_label = if pending {
                "Cancel restart"
            } else {
                "Resume accepting work"
            };
            actions = actions.child(crate::ui::button(
                "draining-cancel-restart",
                cancel_label,
                future_css_gpui::components::ButtonVariant::Ghost,
                !busy,
                cx.listener(move |this, _, _, cx| {
                    this.confirm_restart_now = None;
                    gateway_entity.update(cx, |gateway, cx| {
                        gateway.control(a206_core::GatewayAction::CancelRestart, cx);
                    });
                }),
            ));
            let bar = div()
                .id("draining-gateway-banner")
                .flex()
                .flex_col()
                .gap_2()
                .px_4()
                .py_2()
                .bg(c.warning_subtle)
                .text_color(c.warning_text)
                .text_sm()
                .border_b_1()
                .border_color(c.border_subtle)
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(
                            Icon::new("draining-gateway-icon", IconName::Warning)
                                .size(IconSize::Sm)
                                .color(c.warning_text)
                                .decorative(),
                        )
                        .child(div().flex_1().min_w_0().child(message)),
                )
                .child(actions);
            return Some(bar.into_any_element());
        }

        if !info.needs_restart(a206_core::BUILD_ID) {
            return None;
        }
        let outdated = info.is_outdated(a206_core::BUILD_ID);
        let client_replaced = gateway.local && a206_runtime::control::client_executable_replaced();
        let key = (
            report.target.clone(),
            info.pid,
            info.build.clone(),
            info.executable_replaced || client_replaced,
        );
        if self.dismissed_outdated.as_ref() == Some(&key) {
            return None;
        }
        let gw_build = info
            .build
            .as_deref()
            .unwrap_or("an older build (build ID not reported)");
        let mut message = if client_replaced {
            let default_dir = std::env::var_os("HOME")
                .map(|home| std::path::PathBuf::from(home).join(".agent206"))
                .map(|path| std::fs::canonicalize(&path).unwrap_or(path));
            let data_dir = gateway
                .local_root
                .as_deref()
                .or_else(|| {
                    (!info.data_dir.is_empty())
                        .then(|| std::path::Path::new(info.data_dir.as_str()))
                })
                .and_then(|dir| {
                    let abs = if dir.is_absolute() {
                        dir.to_path_buf()
                    } else {
                        std::env::current_dir().ok()?.join(dir)
                    };
                    Some(std::fs::canonicalize(&abs).unwrap_or(abs))
                });
            if let Some(restart_cmd) = a206_core::local_gateway_restart_command(
                gateway.name.as_deref(),
                data_dir.as_deref(),
                default_dir.as_deref(),
            ) {
                format!(
                    "This app's and the running gateway's executable was replaced or removed on disk ({gw_build}). Relaunch Agent 206 or run `{restart_cmd}` from a terminal so sandboxes and agent sign-in can run."
                )
            } else {
                format!(
                    "This app's and the running gateway's executable was replaced or removed on disk ({gw_build}). Relaunch Agent 206 or restart this local gateway from a terminal so sandboxes and agent sign-in can run."
                )
            }
        } else if info.executable_replaced && !outdated {
            if gateway.local {
                format!(
                    "The running gateway's executable was replaced or removed on disk ({gw_build}). Restart the gateway so sandboxes and agent sign-in can run; you will need to pair the vault again."
                )
            } else {
                format!(
                    "The remote gateway's executable was replaced or removed on disk ({gw_build}). Restart the remote gateway so sandboxes and agent sign-in can run."
                )
            }
        } else if gateway.local {
            format!(
                "Gateway is running an older build ({gw_build}; this app is {}). Restart the gateway to use the current build; you will need to pair the vault again.",
                a206_core::BUILD_ID
            )
        } else {
            format!(
                "Remote gateway is running a different build ({gw_build}; this app is {}). Update the remote agent206 binary, then restart the gateway.",
                a206_core::BUILD_ID
            )
        };
        if active > 0 {
            message.push_str(&format!(" {work} in progress."));
        }
        let mut actions = div().flex().flex_wrap().items_center().gap_2();

        if !client_replaced {
            if active == 0 {
                let gw = gateway_entity.clone();
                actions = actions.child(crate::ui::button(
                    "restart-outdated-gateway",
                    "Restart gateway",
                    future_css_gpui::components::ButtonVariant::Primary,
                    !busy,
                    cx.listener(move |this, _, _, cx| {
                        this.confirm_restart_now = None;
                        gw.update(cx, |gateway, cx| {
                            gateway.control(a206_core::GatewayAction::RestartWhenIdle, cx);
                        });
                    }),
                ));
            } else {
                let gw = gateway_entity.clone();
                actions = actions.child(crate::ui::button(
                    "restart-outdated-when-idle",
                    "Restart when idle",
                    future_css_gpui::components::ButtonVariant::Primary,
                    !busy,
                    cx.listener(move |this, _, _, cx| {
                        this.confirm_restart_now = None;
                        gw.update(cx, |gateway, cx| {
                            gateway.control(a206_core::GatewayAction::RestartWhenIdle, cx);
                        });
                    }),
                ));
                if confirming {
                    let gw = gateway_entity.clone();
                    actions = actions
                        .child(crate::ui::button(
                            "outdated-confirm-restart-now",
                            "Confirm restart (interrupts work)",
                            future_css_gpui::components::ButtonVariant::Danger,
                            !busy,
                            cx.listener(move |this, _, _, cx| {
                                this.confirm_restart_now = None;
                                gw.update(cx, |gateway, cx| {
                                    gateway.control(a206_core::GatewayAction::Restart, cx);
                                });
                            }),
                        ))
                        .child(crate::ui::button(
                            "outdated-keep-waiting",
                            "Keep waiting",
                            future_css_gpui::components::ButtonVariant::Ghost,
                            true,
                            cx.listener(|this, _, _, cx| {
                                this.confirm_restart_now = None;
                                cx.notify();
                            }),
                        ));
                } else {
                    let arm_key = confirm_key.clone();
                    actions = actions.child(crate::ui::button(
                        "outdated-restart-now",
                        "Restart now",
                        future_css_gpui::components::ButtonVariant::Secondary,
                        !busy,
                        cx.listener(move |this, _, _, cx| {
                            this.confirm_restart_now = Some(arm_key.clone());
                            cx.notify();
                        }),
                    ));
                }
            }
        }

        actions = actions.child(crate::ui::button(
            "dismiss-outdated-gateway",
            "Dismiss",
            future_css_gpui::components::ButtonVariant::Ghost,
            true,
            cx.listener(move |this, _, _, cx| {
                this.confirm_restart_now = None;
                this.dismissed_outdated = Some(key.clone());
                cx.notify();
            }),
        ));
        let bar = div()
            .id("outdated-gateway-banner")
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_2()
            .bg(c.warning_subtle)
            .text_color(c.warning_text)
            .text_sm()
            .border_b_1()
            .border_color(c.border_subtle)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        Icon::new("outdated-gateway-icon", IconName::Warning)
                            .size(IconSize::Sm)
                            .color(c.warning_text)
                            .decorative(),
                    )
                    .child(div().flex_1().min_w_0().child(message)),
            )
            .child(actions);
        Some(bar.into_any_element())
    }

    fn banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = Colors::of(cx);
        let gateway = self.shell.gateway.read(cx);
        let failure = gateway.failure.clone()?;
        let text = format!("{} failed: {:#}", failure.doing, failure.report);
        let copy_text = text.clone();
        Some(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .bg(c.danger_subtle)
                .text_color(c.danger_text)
                .text_sm()
                .border_b_1()
                .border_color(c.border_subtle)
                .child(
                    Icon::new("failure-icon", IconName::Error)
                        .size(IconSize::Sm)
                        .color(c.danger_text)
                        .decorative(),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        gpui_kit::component::text::TextView::markdown(
                            "failure-banner-text",
                            crate::ui::escape_markdown(&text),
                        )
                        .selectable(true)
                        .text_color(c.danger_text),
                    ),
                )
                .child(crate::ui::button(
                    "copy-failure",
                    "Copy",
                    future_css_gpui::components::ButtonVariant::Ghost,
                    true,
                    move |_, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                            copy_text.clone(),
                        ));
                    },
                ))
                .child(
                    future_css_gpui::components::Button::new("dismiss-failure", "Dismiss")
                        .variant(future_css_gpui::components::ButtonVariant::Ghost)
                        .size(future_css_gpui::components::ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shell.gateway.update(cx, |gateway, cx| {
                                gateway.failure = None;
                                cx.notify();
                            });
                        })),
                )
                .into_any_element(),
        )
    }
}

/// Human-readable breakdown of active gateway work matching Dioxus
/// `crates/ui/src/shell.rs::active_work_label`.
pub(crate) fn active_work_label(runs: usize, downloads: usize, background: usize) -> String {
    let mut parts = Vec::new();
    match runs {
        0 => {}
        1 => parts.push("1 agent run".to_owned()),
        r => parts.push(format!("{r} agent runs")),
    }
    match downloads {
        0 => {}
        1 => parts.push("1 download".to_owned()),
        d => parts.push(format!("{d} downloads")),
    }
    match background {
        0 => {}
        1 => parts.push("1 background delivery".to_owned()),
        b => parts.push(format!("{b} background deliveries")),
    }
    match parts.len() {
        0 => String::new(),
        1 => parts.remove(0),
        2 => format!("{} and {}", parts[0], parts[1]),
        _ => format!("{}, {} and {}", parts[0], parts[1], parts[2]),
    }
}

/// The tone of the gateway's status: green when connected, and so on.
pub fn link_tone(link: &Link) -> Tone {
    match link {
        Link::Connected => Tone::Success,
        Link::Connecting => Tone::Info,
        Link::Stopped | Link::NotSetUp(_) => Tone::Warning,
        Link::Offline(_) => Tone::Danger,
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        self.follow_menus(cx);
        let content: AnyElement = match self.place {
            Place::Chat(_) => self.chat.clone().into_any_element(),
            Place::Settings(_) => self.settings.clone().into_any_element(),
            _ => self.pages.clone().into_any_element(),
        };
        div()
            .id("workspace")
            .size_full()
            .flex()
            .flex_col()
            .bg(c.canvas)
            .text_color(c.text)
            .font_family(gpui_kit::component::Theme::global(cx).font_family.clone())
            .child(self.title_bar(cx))
            .child(
                div().flex().flex_1().min_h_0().child(self.rail(cx)).child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .children(self.gateway_notice(cx))
                        .children(self.banner(cx))
                        .child(div().flex_1().min_h_0().child(content)),
                ),
            )
    }
}
