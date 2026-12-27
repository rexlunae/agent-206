//! What waits and what runs on the profile's other gateways, below the
//! window's own on the Inbox and Running pages. Opening an entry shows its
//! gateway in this window; nothing here answers anything on it.
use super::Profile;
use crate::pages::{Pages, Shell};
use crate::places::Place;
use crate::ui::{self, Pressable as _, Tone};
use a206_core::others::{Entry, Other};
use future_css_gpui::components::{ButtonVariant, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Div, Task, div};
use std::time::Duration;

/// How often they are read while a page shows them.
const EVERY: Duration = Duration::from_secs(20);
/// How long one has to answer.
const DEADLINE: Duration = Duration::from_secs(15);

/// Reads them until it is dropped.
pub type Follow = Task<()>;

/// Read the other gateways now and then again, for as long as the answer is
/// kept. None is started.
pub fn follow(shell: &Shell, cx: &mut Context<Pages>) -> Follow {
    let gateway = shell.gateway.clone();
    cx.spawn(async move |pages, cx| {
        loop {
            let state = gateway.read_with(cx, |gateway, _| {
                gateway.profile.clone().map(|p| (p, gateway.others()))
            });
            let Some((profile, names)) = state else {
                return;
            };
            let read = |name| {
                let profile: Profile = profile.clone();
                async move { profile.ask(name).await }
            };
            let timer = cx.background_executor().clone();
            let mut drawn = cx.clone();
            a206_runtime::others::round(
                names,
                read,
                || timer.timer(DEADLINE),
                |name, result| {
                    profile.record(name, result);
                    pages.update(&mut drawn, |_, cx| cx.notify()).ok();
                },
            )
            .await;
            timer.timer(EVERY).await;
        }
    })
}

/// Which of their conversations a page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Showing {
    Waiting,
    Running,
}

/// A card for each other gateway; none when the profile has no other.
pub fn cards(shell: &Shell, showing: Showing, cx: &App) -> Vec<Div> {
    let gateway = shell.gateway.read(cx);
    let Some(profile) = &gateway.profile else {
        return Vec::new();
    };
    profile
        .shown(&gateway.others())
        .into_iter()
        .map(|other| card(shell, other, showing, cx))
        .collect()
}

fn card(shell: &Shell, other: Other, showing: Showing, cx: &App) -> Div {
    let name = other.name;
    let status = match (&other.failure, &other.seen) {
        (Some(_), Some(_)) => Some(("Not reached: may be out of date", Tone::Warning)),
        (Some(_), None) => Some(("Not reached", Tone::Warning)),
        (None, None) => Some(("Reading", Tone::Info)),
        (None, Some(_)) => None,
    };
    let switch = {
        let (shell, name) = (shell.clone(), name.clone());
        ui::button(
            format!("open-{name}"),
            "Switch to it",
            ButtonVariant::Ghost,
            true,
            move |_, window, cx| shell.switch(&name, Place::Home, window, cx),
        )
    };
    let head =
        div()
            .flex()
            .items_center()
            .gap_2()
            .children(status.map(|(words, tone)| {
                ui::marked(format!("{name}: {words}"), ui::chip(words, tone, cx))
            }))
            .child(switch)
            .into_any_element();
    let mut body = div().flex().flex_col();
    if let Some(report) = &other.failure {
        body = body.child(ui::small(format!("{report:#}"), cx));
    }
    if let Some(seen) = other.seen {
        let (entries, tickets, nothing) = match showing {
            Showing::Waiting => (seen.waiting, seen.tickets, "Nothing waits for you there"),
            Showing::Running => (seen.running, 0, "Nothing runs there"),
        };
        if entries.is_empty() && tickets == 0 {
            body = body.child(ui::muted(nothing, cx));
        }
        if tickets > 0 {
            let words = ui::count(tickets, "ticket for you", "tickets for you");
            body = body.child(ui::small(words, cx));
        }
        for entry in entries {
            body = body.child(row(shell, &name, entry, cx));
        }
    }
    ui::card_with(format!("Gateway {name}"), Some(head), body, cx)
}

fn row(shell: &Shell, name: &str, entry: Entry, cx: &App) -> AnyElement {
    let (shell, name, thread) = (shell.clone(), name.to_owned(), entry.thread);
    let selector = format!("elsewhere:{}", entry.title);
    let chat = Place::Chat(None);
    ui::row(format!("elsewhere-{thread}"), cx)
        .pressable(cx)
        .debug_selector(move || selector)
        .child(
            Icon::new(format!("elsewhere-icon-{thread}"), chat.icon())
                .size(IconSize::Sm)
                .decorative(),
        )
        .child(ui::clipped(entry.title))
        .when(!entry.asks.is_empty(), |row| {
            row.child(ui::chip(entry.asks, Tone::Warning, cx))
        })
        .on_click(move |_, window, cx| {
            shell.switch(&name, Place::Chat(Some(thread)), window, cx);
        })
        .into_any_element()
}
