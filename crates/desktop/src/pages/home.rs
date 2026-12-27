//! Home: the gateway at a glance, what waits for the user, what runs now,
//! and the latest conversations.
use super::Pages;
use crate::chat::actions;
use crate::gateway::Link;
use crate::places::Place;
use crate::ui::{self, Colors, Pressable as _, Shades as _};
use a206_core::Thread;
use future_css_gpui::IconName;
use future_css_gpui::components::{Button, ButtonVariant, Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, SharedString, Window, div, px};

pub fn render(pages: &Pages, _window: &mut Window, cx: &mut Context<Pages>) -> impl IntoElement {
    let c = Colors::of(cx);
    let gateway = pages.shell.gateway.read(cx);
    let snapshot = gateway.snapshot.clone();
    let link = gateway.link.clone();
    let loaded = gateway.loaded;
    let tone = crate::app::link_tone(&link);
    let waiting = a206_core::waiting::total(&snapshot);
    let running: Vec<&Thread> = snapshot
        .threads
        .iter()
        .filter(|t| t.state.is_active())
        .collect();
    let recent: Vec<&Thread> = crate::chat::recent(&snapshot.threads)
        .into_iter()
        .take(6)
        .collect();
    let providers = snapshot.settings.providers.len();
    let conversations = snapshot
        .threads
        .iter()
        .filter(|t| t.parent.is_none())
        .count();
    let feature = div()
        .flex()
        .items_center()
        .gap_4()
        .p_5()
        .rounded_lg()
        .bg(c.feature)
        .text_color(c.feature_text)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .child(
                    div()
                        .text_2xl()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child("Agent 206"),
                )
                .child(div().text_sm().child(if loaded {
                    format!(
                        "{} conversations · {} running · {} waiting for you · {} model provider{}",
                        conversations,
                        running.len(),
                        waiting,
                        providers,
                        if providers == 1 { "" } else { "s" }
                    )
                } else {
                    link_words(&link)
                })),
        )
        .child(ui::status_pill(
            format!("Gateway {}", link.label().to_lowercase()),
            tone,
            cx,
        ))
        .child(
            Button::new("home-new-chat", "Open chat")
                .variant(ButtonVariant::Secondary)
                .leading_icon(IconName::Send)
                .on_click(cx.listener(|pages, _, window, cx| {
                    pages.shell.go(Place::Chat(None), window, cx)
                })),
        );
    let waiting_card = ui::card(
        "Waiting for you",
        if waiting == 0 {
            ui::muted("Nothing", cx).into_any_element()
        } else {
            div()
                .id("home-waiting")
                .flex()
                .items_center()
                .gap_2()
                .pressable(cx)
                .text_color(c.warning_text)
                .child(
                    Icon::new("home-waiting-icon", IconName::Bell)
                        .size(IconSize::Sm)
                        .decorative(),
                )
                .child(format!("{waiting} to answer"))
                .on_click(cx.listener(|pages, _: &ClickEvent, window, cx| {
                    pages.shell.go(Place::Inbox, window, cx)
                }))
                .into_any_element()
        },
        cx,
    );
    let running_card = ui::card(
        "Running now",
        if running.is_empty() {
            ui::muted("Nothing", cx).into_any_element()
        } else {
            list_of(&running, "running", |_, _| None, cx)
        },
        cx,
    );
    // What the lock of a sealed environment stopped waits for the user's word.
    let stopped: Vec<&Thread> = snapshot
        .threads
        .iter()
        .filter(|t| t.parent.is_none() && !t.annotations.archived)
        .filter(|t| a206_core::words::continuable(t))
        .collect();
    let go_on = |thread: &Thread, cx: &App| actions::continues(&pages.shell, thread, |_| true, cx);
    let stopped_card = (!stopped.is_empty()).then(|| {
        let list = list_of(&stopped, "stopped", go_on, cx);
        ui::card("Stopped when the environment locked", list, cx)
    });
    let recent_card = ui::card(
        "Recent conversations",
        if recent.is_empty() {
            ui::muted("None yet", cx).into_any_element()
        } else {
            list_of(&recent, "recent", |_, _| None, cx)
        },
        cx,
    );
    ui::page(
        "home-page",
        IconName::Home,
        "Home",
        div(),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(feature)
            .children(stopped_card)
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(div().flex_1().child(waiting_card))
                    .child(div().flex_1().child(running_card)),
            )
            .child(recent_card),
        cx,
    )
}

/// What Home says before the gateway sent its state.
fn link_words(link: &Link) -> String {
    match link {
        Link::Connecting | Link::Connected => "Waiting for the gateway".to_owned(),
        Link::Stopped => "The gateway is stopped. Start it in Settings.".to_owned(),
        Link::NotSetUp(_) => "No gateway is set up yet.".to_owned(),
        Link::Offline(Some(report)) => format!("The gateway cannot be reached: {report}"),
        Link::Offline(None) => "The gateway cannot be reached.".to_owned(),
    }
}

/// `threads` in rows that open them, each with what `does` more.
fn list_of(
    threads: &[&Thread],
    prefix: &'static str,
    does: impl Fn(&Thread, &App) -> Option<AnyElement>,
    cx: &mut Context<Pages>,
) -> AnyElement {
    let c = Colors::of(cx);
    let mut column = div().flex().flex_col();
    for thread in threads {
        let id = thread.id;
        let (icon, tone, words) = crate::chat::state_of(thread);
        let does = does(thread, cx);
        column = column.child(
            div()
                .id(SharedString::from(format!("{prefix}-{id}")))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .h(px(32.))
                .rounded_md()
                .pressable(cx)
                .hover(|row| row.bg(c.hover))
                .child(
                    Icon::new(SharedString::from(format!("{prefix}-icon-{id}")), icon)
                        .size(IconSize::Sm)
                        .color(tone.text(&c))
                        .label(ui::name(words)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(thread.title.clone()),
                )
                .children(does.map(|does| ui::apart(format!("{prefix}-does-{id}"), does)))
                .on_click(cx.listener(move |pages, _: &ClickEvent, window, cx| {
                    pages.shell.go(Place::Chat(Some(id)), window, cx);
                })),
        );
    }
    column.into_any_element()
}
