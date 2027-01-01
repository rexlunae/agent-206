//! Sealed environments: the main vault's list of them, the form that makes
//! and changes one, and the window each opens in.
mod form;
#[cfg(unix)]
pub mod window;

pub use form::create;

use crate::app::Bar;
use crate::gateway::{Failure, Gateway};
use crate::ui::{self, Colors, Shades as _, Tone};
use crate::vault::{Ask, Vault, act, confirmed};
use a206_core::{ErrorReport, Id};
use a206_runtime::environments::{self, EnvironmentState};
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, FontWeight, MouseButton, WeakEntity, Window, div,
};

/// The tone an environment's color is shown in.
pub fn tone(color: &str) -> Tone {
    match color {
        "green" | "teal" | "emerald" => Tone::Success,
        "amber" | "orange" | "yellow" => Tone::Warning,
        "red" | "rose" | "pink" => Tone::Danger,
        "violet" | "purple" | "indigo" | "blue" | "sky" | "cyan" => Tone::Info,
        _ => Tone::Neutral,
    }
}

/// The icon named `name`; the command line takes any name.
pub fn icon(name: &str) -> IconName {
    IconName::from_name(name).unwrap_or(IconName::Lock)
}

/// The environments of `vault`, on Vault & security.
pub fn card(vault: &Entity<Vault>, cx: &App) -> Div {
    let state = vault.read(cx);
    let known = match &state.environments {
        Some(Ok(known)) => known.clone(),
        Some(Err(report)) => {
            let problem = ui::problem("Environments not read", report, cx);
            return ui::card("Sealed environments", problem, cx);
        }
        None => return ui::card("Sealed environments", ui::muted("Reading…", cx), cx),
    };
    let idle = !state.busy;
    let mut actions = div().flex().gap_2();
    if known.iter().any(|known| known.unlocked) {
        let vault = vault.clone();
        let lock = move |_: &_, window: &mut Window, cx: &mut App| lock_all(&vault, window, cx);
        let (label, plain) = ("Lock all", ButtonVariant::Ghost);
        actions = actions.child(ui::button("environments", label, plain, idle, lock));
    }
    let add = vault.clone();
    let actions = actions.child(ui::button(
        "environments",
        "New environment…",
        ButtonVariant::Secondary,
        idle,
        move |_, window, cx| create(&add, window, cx),
    ));
    let body = if known.is_empty() {
        ui::muted(
            "An environment keeps its conversations, settings and keys encrypted in a vault of its own, and opens in its own window.",
            cx,
        )
    } else {
        let rows = known.iter().map(|known| row(vault, known, cx));
        div().flex().flex_col().children(rows)
    };
    ui::card_with(
        "Sealed environments",
        Some(actions.into_any_element()),
        body,
        cx,
    )
}

fn row(vault: &Entity<Vault>, known: &EnvironmentState, cx: &App) -> AnyElement {
    let c = Colors::of(cx);
    let (id, draft) = (known.record.id, &known.record.draft);
    let idle = !vault.read(cx).busy;
    let state = if known.unlocked {
        Tone::Success
    } else {
        Tone::Neutral
    };
    let (opens, locks) = (vault.clone(), vault.clone());
    div()
        .id(format!("environment-{id}"))
        .flex()
        .items_center()
        .gap_2()
        .min_h_9()
        .text_sm()
        .child(
            Icon::new(format!("environment-icon-{id}"), icon(&draft.icon))
                .size(IconSize::Sm)
                .color(tone(&draft.color).text(&c))
                .decorative(),
        )
        .child(ui::clipped(draft.name.clone()))
        .child(ui::status_pill(environments::state_words(known), state, cx))
        .when(known.unlocked, |row| {
            let lock = move |_: &_, window: &mut Window, cx: &mut App| {
                let ask = Ask::Environments(environments::Ask::Lock(id));
                act(&locks, "Locking the environment", ask, window, cx);
            };
            let button = Button::new(format!("environment-lock-{id}"), "Lock")
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .disabled(!idle)
                .on_click(lock);
            row.child(ui::marked(format!("Lock {}", draft.name), button))
        })
        .child(ui::marked(
            format!("Open {}", draft.name),
            Button::new(format!("environment-open-{id}"), "Open")
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .on_click(move |_, _, cx| open(&opens, id, cx)),
        ))
        .child(menu(vault, known))
        .into_any_element()
}

fn menu(vault: &Entity<Vault>, known: &EnvironmentState) -> AnyElement {
    let (vault, record) = (vault.clone(), known.record.clone());
    let name = format!("more:{}", record.draft.name);
    ui::more(name, true, move |menu, _, _| {
        let (edits, deletes) = (vault.clone(), vault.clone());
        let (edited, gone) = (record.clone(), record.clone());
        menu.item(
            ui::menu_item("Edit…")
                .on_click(move |_, window, cx| form::edit(&edits, &edited, window, cx)),
        )
        .separator()
        .item(ui::menu_item("Delete…").on_click(move |_, window, cx| {
            let (vault, id) = (deletes.clone(), gone.id);
            ui::confirm(
                format!("Delete {}?", gone.draft.name),
                "Its conversations, settings and keys are gone for good. Project folders stay.",
                "Delete",
                window,
                cx,
                move |window, cx| {
                    let ask = Ask::Environments(environments::Ask::Delete(id));
                    act(&vault, "Deleting the environment", ask, window, cx);
                },
            );
        }))
    })
}

/// Lock every environment of `vault`.
pub fn lock_all(vault: &Entity<Vault>, window: &Window, cx: &mut App) {
    let ask = Ask::Environments(environments::Ask::LockAll);
    act(vault, "Locking the environments", ask, window, cx);
}

/// Open the window of environment `id` of `vault`, which asks to unlock it.
pub fn open(vault: &Entity<Vault>, id: Id, cx: &mut App) {
    vault.update(cx, |vault, cx| open_window(vault, id, cx));
}

fn open_window(vault: &Vault, id: Id, cx: &mut Context<Vault>) {
    let Some(broker) = vault.broker() else {
        return;
    };
    cx.spawn(async move |vault, cx| {
        if let Err(error) = broker.open_window(id).await {
            let report = a206_runtime::error::report(&error);
            vault
                .update(cx, |vault, cx| {
                    vault.tell("Opening the environment", report, cx);
                })
                .ok();
        }
    })
    .detach();
}

/// The band along the top of an environment's window (ENV-031): its icon and
/// name in its color, and near its lock what comes.
pub struct Band {
    tone: Tone,
    icon: IconName,
    name: String,
    /// Said once its lock is near (ENV-023).
    pub warning: Option<String>,
}

impl Band {
    pub fn of(state: Option<&EnvironmentState>) -> Self {
        let Some(state) = state else {
            return Self {
                tone: Tone::Neutral,
                icon: IconName::Lock,
                name: "Sealed environment".to_owned(),
                warning: None,
            };
        };
        let draft = &state.record.draft;
        let warning = environments::warning(state);
        let warns = warning.is_some();
        Self {
            tone: if warns {
                Tone::Warning
            } else {
                tone(&draft.color)
            },
            icon: icon(&draft.icon),
            name: draft.name.clone(),
            warning,
        }
    }

    pub fn shades(&self, c: &Colors) -> Bar {
        let text = self.tone.text(c);
        Bar {
            fill: self.tone.subtle(c),
            text,
            muted: text,
            hover: self.tone.fill(c).opacity(0.2),
        }
    }

    pub fn name(&self, cx: &App) -> Div {
        let text = self.tone.text(&Colors::of(cx));
        div()
            .debug_selector(|| "environment-name".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                Icon::new("environment-icon", self.icon)
                    .size(IconSize::Sm)
                    .color(text)
                    .decorative(),
            )
            .child(self.name.clone())
    }
}

/// The buttons of the band. They are in the title bar, which must not take
/// the press for the start of a move.
pub fn controls(seal: &Seal, gateway: &Entity<Gateway>, warns: bool) -> Div {
    let (stays, locks, gateway) = (seal.clone(), seal.clone(), gateway.clone());
    div()
        .flex()
        .items_center()
        .gap_2()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .children(warns.then(|| {
            ui::button(
                "band",
                "Stay unlocked",
                ButtonVariant::Primary,
                true,
                move |_, _, cx| stays.stay(cx),
            )
        }))
        .child(ui::marked(
            "Lock",
            Button::new("band-lock", "Lock")
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .leading_icon(IconName::Lock)
                .on_click(move |_, _, cx| locks.lock(&gateway, cx)),
        ))
}

/// What the window's title says of the environment to the rest of the
/// system.
pub fn window_title(state: Option<&EnvironmentState>) -> String {
    match state {
        None => "Agent 206".to_owned(),
        Some(state) => {
            let name = &state.record.draft.name;
            let locked = if state.unlocked { "" } else { " (locked)" };
            format!("{name}{locked} — Agent 206")
        }
    }
}

/// Told while an unlocked environment's gateway does not run.
pub fn gateway_gone(cx: &App) -> AnyElement {
    let c = Colors::of(cx);
    div()
        .debug_selector(|| "environment-gateway-gone".to_owned())
        .px_4()
        .py_2()
        .bg(c.warning_subtle)
        .text_color(c.warning_text)
        .text_sm()
        .border_b_1()
        .border_color(c.border_subtle)
        .child("The gateway of this environment does not answer. Lock the environment and unlock it to start it again.")
        .into_any_element()
}

/// What an environment's own window knows of it beside its gateway: the main
/// vault, which says how it stands and locks it.
#[derive(Clone)]
pub struct Seal {
    pub main: Entity<Vault>,
    pub id: Id,
}

impl Seal {
    /// How the environment stands, while the main vault says so.
    pub fn state<'a>(&self, cx: &'a App) -> Option<&'a EnvironmentState> {
        let known = self.main.read(cx).environments.as_ref()?.as_ref().ok()?;
        known.iter().find(|known| known.record.id == self.id)
    }

    /// Tell the main vault something of this environment. The answer comes
    /// once it was heard.
    fn tell(
        &self,
        ask: environments::Ask,
        cx: &App,
        done: impl FnOnce(Result<(), ErrorReport>, &mut App) + 'static,
    ) {
        let Some(broker) = self.main.read(cx).broker() else {
            return;
        };
        let main = self.main.clone();
        cx.spawn(async move |cx| {
            let answer = broker.environments(ask).await;
            cx.update(|cx| {
                main.update(cx, Vault::look);
                done(answer.map(drop).map_err(|failure| failure.report), cx);
            });
        })
        .detach();
    }

    /// Lock the environment, which ends its window. A refusal shows in the
    /// banner of `gateway`'s window.
    pub fn lock(&self, gateway: &Entity<Gateway>, cx: &App) {
        let gateway = gateway.downgrade();
        self.tell(environments::Ask::Lock(self.id), cx, move |locked, cx| {
            let Err(report) = locked else { return };
            gateway
                .update(cx, |gateway, cx| {
                    gateway.failure = Some(Failure {
                        doing: "Locking the environment".to_owned(),
                        report,
                    });
                    cx.notify();
                })
                .ok();
        });
    }

    /// The user is here: the time until it locks starts again.
    pub fn stay(&self, cx: &App) {
        self.tell(environments::Ask::Input(self.id), cx, |heard, _| {
            if let Err(error) = heard {
                // The next look at the environment shows what is wrong.
                tracing::warn!(%error, "the user's input was not reported");
            }
        });
    }
}

/// Unlock environment `id` with its gateway. `None` when the user did not
/// confirm that it is them.
async fn unlock(
    vault: &WeakEntity<Vault>,
    id: Id,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Option<Result<(), ErrorReport>> {
    let broker = vault.read_with(cx, |vault, _| vault.broker()).ok()??;
    let ask = || broker.environments(environments::Ask::Unlock(id));
    let answer = confirmed(vault, "Unlocking the environment", ask, cx).await?;
    Some(answer.map(drop).map_err(|failure| failure.report))
}
