//! Inbox: everything agents wait on the user for, from every conversation,
//! answered in place, and the tickets the user is to act on.
use super::Pages;
use crate::gateways::{self, Showing};
use crate::places::Place;
use crate::tickets;
use crate::ui::{self, Colors};
use crate::waiting::Waiting;
use a206_core::Id;
use a206_core::words::wanted;
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Div, FontWeight, SharedString, div};

/// What waits outside the conversations, under `title`.
fn group(title: &'static str, icon: IconName, body: impl IntoElement, cx: &App) -> Div {
    let icon = Icon::new(title, icon)
        .size(IconSize::Sm)
        .color(Colors::of(cx).muted)
        .decorative();
    let name = div().font_weight(FontWeight::SEMIBOLD).child(title);
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().flex().items_center().gap_2().child(icon).child(name))
        .child(body)
}

pub fn render(pages: &mut Pages, cx: &mut Context<Pages>) -> impl IntoElement {
    let c = Colors::of(cx);
    let snapshot = pages.shell.gateway.read(cx).snapshot.clone();
    let threads = a206_core::waiting::conversations(&snapshot);
    let open: Vec<Id> = threads.iter().map(|t| t.id).collect();
    pages.waiting.retain(|id, _| open.contains(id));
    let lent = pages.shell.vault.read(cx).waiting() > 0;
    let tickets = &snapshot.user_tickets;
    let body = if threads.is_empty() && tickets.is_empty() && !lent {
        EmptyState::new("inbox-empty", "Nothing waits for you")
            .icon(IconName::Bell)
            .description("Approvals, questions, requests and tickets from agents show up here.")
            .into_any_element()
    } else {
        let mut column = div().flex().flex_col().gap_5();
        if lent {
            let lent = pages.lent.clone();
            column = column.child(group("Credentials", IconName::Lock, lent, cx));
        }
        for thread in threads {
            let id = thread.id;
            let shell = pages.shell.clone();
            let cards = pages
                .waiting
                .entry(id)
                .or_insert_with(|| cx.new(|cx| Waiting::new(id, shell, cx)))
                .clone();
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(
                                    SharedString::from(format!("inbox-icon-{id}")),
                                    IconName::Send,
                                )
                                .size(IconSize::Sm)
                                .color(c.muted)
                                .decorative(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(thread.title.clone()),
                            )
                            .child(
                                Button::new(
                                    SharedString::from(format!("inbox-open-{id}")),
                                    "Open conversation",
                                )
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(
                                    move |pages, _, window, cx| {
                                        pages.shell.go(Place::Chat(Some(id)), window, cx);
                                    },
                                )),
                            ),
                    )
                    .child(cards),
            );
        }
        if !tickets.is_empty() {
            let rows = tickets.iter().map(|ticket| {
                let project = snapshot.projects.iter().find(|p| p.id == ticket.project);
                let words = match project {
                    Some(project) => format!("{} · {}", wanted(ticket), project.name),
                    None => wanted(ticket).to_owned(),
                };
                tickets::row(&pages.shell, ticket, &words, cx)
            });
            let rows = div().flex().flex_col().children(rows);
            column = column.child(group("Tickets", IconName::Check, rows, cx));
        }
        column.into_any_element()
    };
    let others = gateways::cards(&pages.shell, Showing::Waiting, cx);
    let body = div().flex().flex_col().gap_4().child(body).children(others);
    ui::page("inbox-page", IconName::Bell, "Inbox", div(), body, cx)
}
