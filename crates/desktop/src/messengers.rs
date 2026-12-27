//! Messengers: the accounts on chat services whose allowed chats talk to
//! agents, each in a conversation of its own.
mod details;
mod form;

use crate::pages::Shell;
use crate::ui::{self, Tone};
use a206_core::{Command, MessengerConfig, MessengerState, MessengerStatus, Settings};
use future_css_gpui::IconName;
use future_css_gpui::components::{ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Div, SharedString, Window, div, px};

/// Open the form on `messenger`.
pub fn edit(shell: &Shell, messenger: &MessengerConfig, window: &mut Window, cx: &mut App) {
    form::open(shell, Some(messenger), window, cx);
}

/// Open the form for an account that is not set up yet.
pub fn add(shell: &Shell, window: &mut Window, cx: &mut App) {
    form::open(shell, None, window, cx);
}

pub fn render(shell: &Shell, cx: &App) -> Div {
    let gateway = shell.gateway.read(cx);
    let ready = gateway.ready();
    let messengers = &gateway.settings().messengers;
    let add = || {
        let shell = shell.clone();
        ui::button(
            "messengers",
            "Add a messenger…",
            ButtonVariant::Primary,
            ready,
            move |_, window, cx| add(&shell, window, cx),
        )
    };
    let import = {
        let shell = shell.clone();
        ui::button(
            "messengers",
            "Import…",
            ButtonVariant::Secondary,
            ready,
            move |_, window, cx| crate::imports::open(&shell, window, cx),
        )
    };
    if messengers.is_empty() {
        let body = EmptyState::new("messengers-empty", "No messengers yet")
            .icon(IconName::Send)
            .description("Talk to agents from Telegram, Matrix, Discord, Slack, IRC, Signal or Beeper, or let them post to a webhook.")
            .action(add());
        return ui::page("messengers", IconName::Mail, "Messengers", import, body, cx);
    }
    let mut list = div().flex().flex_col();
    for config in messengers {
        list = list.child(row(shell, config, cx));
    }
    let body = ui::card_with("Accounts", None, list, cx);
    let actions = div().flex().gap_2().child(import).child(add());
    ui::page(
        "messengers",
        IconName::Mail,
        "Messengers",
        actions,
        body,
        cx,
    )
}

/// How `name` stands, as the gateway last said.
fn status(shell: &Shell, name: &str, cx: &App) -> MessengerStatus {
    let known = &shell.gateway.read(cx).snapshot.messengers;
    let status = known.iter().find(|status| status.name == name);
    status.cloned().unwrap_or_default()
}

/// How it stands, in color.
fn pill(config: &MessengerConfig, status: &MessengerStatus, cx: &App) -> AnyElement {
    let tone = match status.state {
        MessengerState::Connected | MessengerState::Ready => Tone::Success,
        MessengerState::Connecting => Tone::Info,
        MessengerState::WaitingForVault => Tone::Warning,
        MessengerState::Failed => Tone::Danger,
        MessengerState::Stopped => Tone::Neutral,
    };
    let label = match status.state {
        MessengerState::Stopped if !config.enabled => "Off",
        state => state.label(),
    };
    ui::status_pill(label.to_owned(), tone, cx).into_any_element()
}

/// Whether the gateway holds or seeks a connection for it.
fn running(status: &MessengerStatus) -> bool {
    matches!(
        status.state,
        MessengerState::Connected | MessengerState::Connecting | MessengerState::WaitingForVault
    )
}

/// Save `edit` of the messenger called `name`.
fn change(shell: &Shell, name: &str, edit: impl FnOnce(&mut MessengerConfig), cx: &mut App) {
    let change = |settings: &mut Settings| {
        let known = settings.messengers.iter_mut();
        if let Some(messenger) = known.into_iter().find(|known| known.name == name) {
            edit(messenger);
        }
    };
    shell
        .gateway
        .update(cx, |gateway, cx| gateway.save_settings(change, cx));
}

/// The switch that turns it on or off.
fn switch(shell: &Shell, config: &MessengerConfig, cx: &App) -> AnyElement {
    let (shell, name) = (shell.clone(), config.name.clone());
    let ready = shell.gateway.read(cx).ready();
    ui::switch(
        format!("Turn on {name}"),
        config.enabled,
        ready,
        move |on, _, cx| change(&shell, &name, |messenger| messenger.enabled = *on, cx),
    )
}

fn row(shell: &Shell, config: &MessengerConfig, cx: &App) -> impl IntoElement + use<> {
    let status = status(shell, &config.name, cx);
    let (opened, name) = (shell.clone(), config.name.clone());
    let selector = format!("messenger:{name}");
    let icon = Icon::new(
        SharedString::from(format!("messenger-icon-{name}")),
        IconName::Send,
    )
    .size(IconSize::Sm)
    .decorative();
    let service = match &status.account {
        Some(account) => format!("{}, {account}", config.kind.label()),
        None => config.kind.label().to_owned(),
    };
    let chats = if config.kind.is_send_only() {
        "Only sends".to_owned()
    } else {
        ui::count(config.allowed_chats.len(), "chat", "chats")
    };
    let asking = details::asking(config, &status).len();
    ui::row(selector.clone(), cx)
        .debug_selector(move || selector)
        .child(icon)
        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(ui::small(service, cx).truncate()),
        )
        .child(
            div()
                .w(px(170.))
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .child(ui::small(chats, cx))
                .when(asking > 0, |cell| {
                    let asks = format!("{asking} waiting");
                    cell.child(ui::chip(asks, Tone::Warning, cx))
                }),
        )
        .child(
            div()
                .w(px(140.))
                .flex_none()
                .flex()
                .child(pill(config, &status, cx)),
        )
        .child(ui::apart(
            format!("messenger-switch-{name}"),
            switch(shell, config, cx),
        ))
        .child(more(shell, config, &status, cx))
        .on_click(move |_: &ClickEvent, window, cx| details::open(&opened, &name, window, cx))
}

fn more(shell: &Shell, config: &MessengerConfig, status: &MessengerStatus, cx: &App) -> AnyElement {
    let ready = shell.gateway.read(cx).ready();
    let (shell, config) = (shell.clone(), config.clone());
    let connects = config.enabled && !config.kind.is_send_only();
    let running = running(status);
    let id = format!("messenger-more-{}", config.name);
    let menu = ui::more(
        format!("more:{}", config.name),
        ready,
        move |mut menu, _, _| {
            let (editing, edited) = (shell.clone(), config.clone());
            menu = menu.item(ui::menu_item("Edit…").on_click(move |_, window, cx| {
                form::open(&editing, Some(&edited), window, cx);
            }));
            if connects {
                let (sending, name) = (shell.clone(), config.name.clone());
                let label = if running { "Disconnect" } else { "Connect" };
                menu = menu.item(ui::menu_item(label).on_click(move |_, _, cx| {
                    connect(&sending, &name, !running, cx);
                }));
            }
            let (removing, name) = (shell.clone(), config.name.clone());
            menu.item(ui::menu_item("Remove…").on_click(move |_, window, cx| {
                remove(&removing, &name, window, cx);
            }))
        },
    );
    ui::apart(id, menu)
}

fn connect(shell: &Shell, name: &str, connect: bool, cx: &mut App) {
    let name = name.to_owned();
    if connect {
        shell.send("Connecting", Command::ConnectMessenger { name }, cx);
    } else {
        shell.send("Disconnecting", Command::DisconnectMessenger { name }, cx);
    }
}

fn remove(shell: &Shell, name: &str, window: &mut Window, cx: &mut App) {
    let (gateway, name) = (shell.gateway.clone(), name.to_owned());
    ui::confirm(
        format!("Remove {name}?"),
        "Its chats no longer reach an agent. Their conversations stay, and so do its keys in the vault.",
        "Remove",
        window,
        cx,
        move |_, cx| {
            let change = |settings: &mut Settings| settings.messengers.retain(|m| m.name != name);
            gateway.update(cx, |gateway, cx| gateway.save_settings(change, cx));
        },
    );
}
