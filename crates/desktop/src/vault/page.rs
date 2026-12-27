//! Settings, Vault & security: how the vault stands, and the credentials in
//! it.
use super::leases::{self, Leases};
use super::{
    Ask, Credential, Place, Vault, act, credential, import, key, lock, pair, setup, unlock,
};
use crate::environments;
use crate::pages::Shell;
use crate::places::Section;
use crate::ui::{self, Tone};
use a206_core::BUILD_ID;
use a206_vault_channel::panel::{kind_words, policy_words};
use a206_vault_channel::{CredentialKind, Request, Status};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Div, Entity, Pixels, SharedString, Window, div, px};

pub fn render(shell: &Shell, lent: &Entity<Leases>, cx: &App) -> impl IntoElement {
    let vault = &shell.vault;
    let (icon, title) = (Section::Security.icon(), Section::Security.label());
    let state = vault.read(cx);
    let body = match &state.place {
        Place::Nowhere => EmptyState::new("vault-empty", "No gateway is set up")
            .icon(icon)
            .description("Its vault shows here once one is.")
            .into_any_element(),
        Place::There => EmptyState::new("vault-empty", "The vault is on the gateway’s computer")
            .icon(icon)
            .description("Unlock and change it there, with `agent206 vault`.")
            .into_any_element(),
        Place::Here(_) => div()
            .flex()
            .flex_col()
            .gap_4()
            .child(standing(vault, cx))
            .children(state.is_unlocked().then(|| credentials(shell, cx)))
            .children(
                state
                    .is_unlocked()
                    .then(|| leases::page_card(state, lent, cx)),
            )
            // Their keys are in this vault.
            .children((state.is_unlocked() && !state.sealed).then(|| environments::card(vault, cx)))
            .into_any_element(),
    };
    let again = vault.clone();
    let refresh = matches!(state.place, Place::Here(_))
        .then(|| ui::refresh(move |_, _, cx| again.update(cx, Vault::changed)));
    ui::page(
        "security-page",
        icon,
        title,
        div().children(refresh),
        body,
        cx,
    )
}

/// A button that does `act` with the vault.
fn button(
    vault: &Entity<Vault>,
    label: &'static str,
    variant: ButtonVariant,
    cx: &App,
    act: impl Fn(&Entity<Vault>, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let ready = !vault.read(cx).busy;
    let vault = vault.clone();
    ui::button("vault", label, variant, ready, move |_, window, cx| {
        act(&vault, window, cx);
    })
}

fn pill(status: &Status, cx: &App) -> Div {
    let (label, tone) = match status {
        status if !status.exists => ("No vault", Tone::Neutral),
        status if status.unlocked => ("Unlocked", Tone::Success),
        _ => ("Locked", Tone::Warning),
    };
    ui::status_pill(label, tone, cx)
}

/// The vault itself: locked or not, two-factor, the gateway and agents.
fn standing(vault: &Entity<Vault>, cx: &App) -> Div {
    let state = vault.read(cx);
    let Some(status) = &state.status else {
        let body = match &state.failure {
            Some(report) => ui::problem("The vault did not answer", report, cx),
            None => ui::muted("Reading…", cx),
        };
        return ui::card("Vault", body, cx);
    };
    let (first, other) = (ButtonVariant::Primary, ButtonVariant::Secondary);
    let actions = div().flex().gap_2();
    // An environment's own vault opens and locks with it.
    let actions = if state.sealed {
        actions
    } else if !status.exists {
        actions
            .child(button(
                vault,
                "Import from RustyClaw…",
                other,
                cx,
                import::open,
            ))
            .child(button(vault, "Create…", first, cx, setup::create))
    } else if !status.unlocked {
        actions.child(button(
            vault,
            "Unlock…",
            first,
            cx,
            |vault, window, cx| {
                unlock::open(vault, None, window, cx);
            },
        ))
    } else {
        actions.child(button(vault, "Lock", other, cx, |vault, window, cx| {
            lock(vault, window, cx);
        }))
    };
    let mut rows =
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::field_row("Status", pill(status, cx), cx));
    if !status.exists {
        rows = rows.child(ui::muted(
            "The vault keeps API keys and other credentials encrypted. Agents use them without seeing them.",
            cx,
        ));
    }
    if let Some(on) = status.totp_enrolled.filter(|_| !state.sealed) {
        let turn = if on {
            button(vault, "Turn off…", ButtonVariant::Ghost, cx, setup::remove)
        } else {
            button(vault, "Set up…", other, cx, setup::enroll)
        };
        let pill = if on {
            ui::status_pill("On", Tone::Success, cx)
        } else {
            ui::status_pill("Off", Tone::Warning, cx)
        };
        let value = div().flex().items_center().gap_2().child(pill).child(turn);
        rows = rows.child(ui::field_row("Two-factor", value, cx));
    }
    let gateway = state.gateway.read(cx);
    if let Some(info) = pair::running(gateway).filter(|_| status.unlocked) {
        let outdated = info.is_outdated(BUILD_ID);
        // What the gateway says of itself is newer than what the broker does.
        let paired = info.vault_paired.or(status.gateway_paired);
        let value = div().flex().items_center().gap_2();
        let value = match paired {
            Some(true) => value.child(ui::status_pill("Can use the vault", Tone::Success, cx)),
            _ => value
                .child(ui::status_pill("Cannot use the vault", Tone::Warning, cx))
                .child(button(
                    vault,
                    "Pair",
                    other,
                    cx,
                    move |vault, window, cx| {
                        if outdated {
                            pair::open(vault, window, cx);
                        } else {
                            act(vault, "Pairing the gateway", Ask::Pair, window, cx);
                        }
                    },
                )),
        };
        rows = rows.child(ui::field_row("Gateway", value, cx));
    }
    if let Some(on) = status.agent_access {
        let changing = vault.clone();
        let value = ui::switch("Agent access", on, !state.busy, move |on, window, cx| {
            let enabled = *on;
            let doing = if enabled {
                "Letting agents use credentials"
            } else {
                "Keeping agents from credentials"
            };
            let ask = Ask::of(move || Request::SetAgentAccess { enabled });
            act(&changing, doing, ask, window, cx);
        });
        rows = rows
            .child(ui::field_row("Agent access", value, cx))
            .child(ui::small("Each credential’s own rules still apply.", cx));
    }
    ui::card_with("Vault", Some(actions.into_any_element()), rows, cx)
}

fn icon(kind: CredentialKind) -> IconName {
    match kind {
        CredentialKind::ApiKey | CredentialKind::Token | CredentialKind::HttpPasskey => {
            IconName::Lock
        }
        CredentialKind::UsernamePassword | CredentialKind::FormAutofill => IconName::User,
        CredentialKind::SshKey => IconName::Terminal,
        CredentialKind::PaymentMethod | CredentialKind::SecureNote | CredentialKind::Other => {
            IconName::File
        }
    }
}

/// What the vault holds.
fn credentials(shell: &Shell, cx: &App) -> Div {
    let vault = &shell.vault;
    let state = vault.read(cx);
    let add = button(vault, "Add a key…", ButtonVariant::Secondary, cx, key::open);
    let mut list = div().flex().flex_col();
    if let Some(report) = &state.unread {
        list = list.child(ui::problem("Credentials not read", report, cx));
    }
    match &state.credentials {
        None if state.unread.is_none() => list = list.child(ui::muted("Reading…", cx)),
        None => {}
        Some(all) => {
            if all.entries.is_empty() {
                list = list.child(ui::muted("Nothing is stored yet.", cx));
            }
            if !all.entries.is_empty() {
                list = list.child(headings(cx));
            }
            for entry in &all.entries {
                list = list.child(row(shell, entry, cx));
            }
            if all.legacy > 0 {
                let older = ui::count(all.legacy, "older entry shows", "older entries show");
                let older = format!("{older} only in `agent206 vault list`.");
                list = list.child(ui::small(older, cx));
            }
        }
    }
    ui::card_with("Credentials", Some(add), list, cx)
}

/// How wide the kind of a credential is, and the space of its switch.
const KIND: Pixels = px(96.);
const SWITCH: Pixels = px(28.);

/// A column as wide as its neighbors.
fn column() -> Div {
    div().flex_1().min_w_0()
}

/// What each part of the rows says.
fn headings(cx: &App) -> Div {
    div()
        .flex()
        .gap_2()
        // Past the icon of a row.
        .pl(px(32.))
        .pr_2()
        .pb_1()
        .child(column().child(ui::small("Label", cx)))
        .child(ui::small("Kind", cx).w(KIND).flex_none())
        .child(column().child(ui::small("May be sent to", cx)))
        .child(column().child(ui::small("Agents may use it", cx)))
        .child(ui::small("On", cx).w(SWITCH).flex_none())
}

fn row(shell: &Shell, entry: &Credential, cx: &App) -> impl IntoElement {
    let (opens, name) = (shell.clone(), entry.name.clone());
    let meta = &entry.meta;
    let to = match meta.destinations.as_slice() {
        [] => "Nowhere".to_owned(),
        [one] => one.clone(),
        [one, more @ ..] => format!("{one} and {} more", more.len()),
    };
    let selector = format!("credential:{}", entry.name);
    ui::row(selector.clone(), cx)
        .debug_selector(move || selector)
        .child(
            Icon::new(
                SharedString::from(format!("credential-icon-{}", entry.name)),
                icon(meta.kind),
            )
            .size(IconSize::Sm)
            .decorative(),
        )
        .child(ui::clipped(meta.label.clone()))
        .child(
            ui::small(kind_words(meta.kind), cx)
                .w(KIND)
                .flex_none()
                .truncate(),
        )
        .child(column().child(ui::small(to, cx).truncate()))
        .child(column().child(ui::small(policy_words(&meta.policy), cx).truncate()))
        .child(ui::apart(
            format!("credential-switch-{}", entry.name),
            credential::switch(&shell.vault, entry, cx),
        ))
        .on_click(move |_: &ClickEvent, window, cx| {
            credential::open(&opens, name.clone(), window, cx);
        })
}
