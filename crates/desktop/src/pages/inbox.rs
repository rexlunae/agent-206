//! Inbox: everything agents wait on the user for, from every conversation,
//! answered in place.
use super::Pages;
use crate::gateways::{self, Showing};
use crate::places::Place;
use crate::ui::{self, Colors};
use crate::waiting::Waiting;
use a206_core::Id;
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonSize, ButtonVariant, EmptyState, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{Context, FontWeight, SharedString, div};

pub fn render(pages: &mut Pages, cx: &mut Context<Pages>) -> impl IntoElement {
    let c = Colors::of(cx);
    let snapshot = pages.shell.gateway.read(cx).snapshot.clone();
    let threads = a206_core::waiting::conversations(&snapshot);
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
        column.into_any_element()
    };
    let others = gateways::cards(&pages.shell, Showing::Waiting, cx);
    let body = div().flex().flex_col().gap_4().child(body).children(others);
    ui::page("inbox-page", IconName::Bell, "Inbox", div(), body, cx)
}
