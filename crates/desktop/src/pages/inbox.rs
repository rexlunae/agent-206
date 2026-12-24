//! Inbox: everything agents wait on the user for, from every conversation,
//! answered in place.
use super::Pages;
use crate::places::Place;
use crate::ui::{self, Colors};
use crate::waiting::{self, Waiting};
use a206_core::{Id, Snapshot, Thread};
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{Context, FontWeight, SharedString, div};

/// How many things wait on the user, across conversations.
pub fn waiting_count(snapshot: &Snapshot) -> usize {
    snapshot.threads.iter().map(waiting::count).sum()
}

/// When the oldest thing `thread` waits on was asked, in seconds.
fn asked_at(thread: &Thread) -> u64 {
    let approvals = thread.approvals.iter().map(|a| a.requested_at);
    let prompts = thread.prompts.iter().map(|p| p.requested_at);
    let folders = thread.folder_requests.iter().map(|f| f.requested_at);
    let changes = waiting::open_app_requests(thread).map(|r| r.at);
    approvals
        .chain(prompts)
        .chain(folders)
        .chain(changes)
        .min()
        .unwrap_or(u64::MAX)
}

pub fn render(pages: &mut Pages, cx: &mut Context<Pages>) -> impl IntoElement {
    let c = Colors::of(cx);
    let snapshot = pages.shell.gateway.read(cx).snapshot.clone();
    let mut threads: Vec<&Thread> = snapshot
        .threads
        .iter()
        .filter(|t| waiting::count(t) > 0)
        .collect();
    threads.sort_by_key(|t| asked_at(t));
    let open: Vec<Id> = threads.iter().map(|t| t.id).collect();
    pages.waiting.retain(|id, _| open.contains(id));
    let body = if threads.is_empty() {
        EmptyState::new("inbox-empty", "Nothing waits for you")
            .icon(IconName::Bell)
            .description("Approvals, questions and requests from agents show up here.")
            .into_any_element()
    } else {
        let mut column = div().flex().flex_col().gap_5();
        for thread in threads {
            let id = thread.id;
            let gateway = pages.shell.gateway.clone();
            let cards = pages
                .waiting
                .entry(id)
                .or_insert_with(|| cx.new(|cx| Waiting::new(id, gateway, cx)))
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
        column.into_any_element()
    };
    ui::page("inbox-page", IconName::Bell, "Inbox", div(), body, cx)
}
