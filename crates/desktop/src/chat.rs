//! Chat: every conversation in a list beside the one that is open.
pub mod composer;
pub mod conversation;
mod message;

use crate::gateway::Gateway;
use crate::ui::{Colors, Tone};
use a206_core::{Command, Id, Mode, Reply, Thread};
use conversation::Conversation;
use future_css_gpui::IconName;
use future_css_gpui::components::{Icon, IconSize, Text, TextRole, TextTone};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Entity, SharedString, WeakEntity, Window, div, px,
};
use std::collections::HashMap;

pub use conversation::state_of;

/// The Chat area: the conversation list and the open conversation.
pub struct ChatArea {
    gateway: Entity<Gateway>,
    workspace: WeakEntity<crate::app::Workspace>,
    filter: Entity<InputState>,
    open: Option<Id>,
    /// Each conversation opened keeps its view, and with it its draft.
    views: HashMap<Id, Entity<Conversation>>,
}

impl ChatArea {
    pub fn new(
        gateway: Entity<Gateway>,
        workspace: WeakEntity<crate::app::Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by title"));
        cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        cx.observe(&gateway, |_, _, cx| cx.notify()).detach();
        Self {
            gateway,
            workspace,
            filter,
            open: None,
            views: HashMap::new(),
        }
    }

    pub fn open_id(&self) -> Option<Id> {
        self.open
    }

    /// Show `id`, or the most recent conversation when none is named.
    pub fn open(&mut self, id: Option<Id>, window: &mut Window, cx: &mut Context<Self>) {
        let id = id.or(self.open).or_else(|| {
            let snapshot = &self.gateway.read(cx).snapshot;
            recent(&snapshot.threads).first().map(|t| t.id)
        });
        self.open = id;
        if let Some(id) = id {
            let gateway = self.gateway.clone();
            let view = self
                .views
                .entry(id)
                .or_insert_with(|| cx.new(|cx| Conversation::new(id, gateway, window, cx)))
                .clone();
            view.update(cx, |view, cx| view.focus_composer(window, cx));
        }
        cx.notify();
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let window_handle = window.window_handle();
        self.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Starting a conversation",
                Command::CreateThread {
                    title: "New conversation".to_owned(),
                    mode: Mode::Chat,
                },
                cx,
                move |_, result, cx| {
                    let Ok(Reply::Thread(thread)) = result else {
                        return;
                    };
                    let id = thread.id;
                    // Opened where the user is, once the window is free.
                    cx.defer(move |cx| {
                        window_handle
                            .update(cx, |_, window, cx| {
                                weak.update(cx, |chat, cx| {
                                    chat.open(Some(id), window, cx);
                                    if let Some(workspace) = chat.workspace.upgrade() {
                                        workspace.update(cx, |workspace, cx| {
                                            workspace.place = crate::places::Place::Chat(Some(id));
                                            cx.notify();
                                        });
                                    }
                                })
                                .ok();
                            })
                            .ok();
                    });
                },
            );
        });
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let gateway = self.gateway.read(cx);
        let filter = self.filter.read(cx).value().to_lowercase();
        let pinned = gateway.settings().pinned_threads.clone();
        let ready = gateway.ready();
        let loaded = gateway.loaded;
        let shown: Vec<Row> = recent(&gateway.snapshot.threads)
            .into_iter()
            .filter(|t| filter.is_empty() || t.title.to_lowercase().contains(&filter))
            .map(Row::of)
            .collect();
        let empty = shown.is_empty();
        let (pins, rest): (Vec<Row>, Vec<Row>) =
            shown.into_iter().partition(|t| pinned.contains(&t.id));
        let mut rows = div().flex().flex_col().py_1();
        if !pins.is_empty() {
            rows = rows.child(group_heading("Pinned", cx));
            for row in pins {
                rows = rows.child(self.row(row, cx));
            }
            if !rest.is_empty() {
                rows = rows.child(group_heading("Recent", cx));
            }
        }
        for row in rest {
            rows = rows.child(self.row(row, cx));
        }
        if empty {
            rows = rows.child(div().p_4().text_sm().text_color(c.muted).child(if !loaded {
                "Waiting for the gateway"
            } else if filter.is_empty() {
                "No conversations yet"
            } else {
                "No titles match"
            }));
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(280.))
            .h_full()
            .bg(c.surface)
            .border_r_1()
            .border_color(c.border_subtle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h(px(52.))
                    .flex_none()
                    .border_b_1()
                    .border_color(c.border_subtle)
                    .child(
                        div()
                            .flex_1()
                            .child(Text::new("Chat").role(TextRole::Heading5)),
                    )
                    .child(
                        future_css_gpui::components::Button::new("new-chat", "New chat")
                            .variant(future_css_gpui::components::ButtonVariant::Primary)
                            .size(future_css_gpui::components::ButtonSize::Sm)
                            .leading_icon(IconName::Plus)
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.new_chat(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .flex_none()
                    .child(Input::new(&self.filter).id("chat-filter").cleanable(true)),
            )
            .child(
                div()
                    .id("conversation-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(rows),
            )
    }

    fn row(&self, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let c = Colors::of(cx);
        let current = self.open == Some(row.id);
        let Row {
            id,
            title,
            icon,
            tone,
            state,
            when,
        } = row;
        div()
            .id(SharedString::from(format!("thread-{id}")))
            .flex()
            .items_center()
            .gap_2()
            .mx_1()
            .px_2()
            .h(px(32.))
            .rounded_md()
            .cursor_pointer()
            .text_sm()
            .when(current, |row| {
                row.bg(c.nav_selected).text_color(c.nav_selected_text)
            })
            .when(!current, |row| row.hover(|row| row.bg(c.hover)))
            .child(
                Icon::new(SharedString::from(format!("thread-state-{id}")), icon)
                    .size(IconSize::Sm)
                    .color(if current {
                        c.nav_selected_text
                    } else {
                        tone.text(&c)
                    })
                    .label(crate::ui::name(state)),
            )
            .child(div().flex_1().min_w_0().truncate().child(title))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(if current {
                        c.nav_selected_text
                    } else {
                        c.subtle_text
                    })
                    .child(when),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.open(Some(id), window, cx);
                if let Some(workspace) = this.workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.place = crate::places::Place::Chat(Some(id));
                        cx.notify();
                    });
                }
            }))
            .into_any_element()
    }
}

/// What a row of the conversation list shows.
struct Row {
    id: Id,
    title: String,
    icon: IconName,
    tone: Tone,
    state: &'static str,
    when: String,
}

impl Row {
    fn of(thread: &Thread) -> Self {
        let (icon, tone, state) = state_of(thread);
        Self {
            id: thread.id,
            title: thread.title.clone(),
            icon,
            tone,
            state,
            when: thread
                .messages
                .last()
                .map(|m| crate::ui::ago(m.at))
                .unwrap_or_default(),
        }
    }
}

fn group_heading(label: &'static str, cx: &App) -> impl IntoElement {
    div()
        .px_3()
        .pt_2()
        .pb_1()
        .child(
            Text::new(label)
                .role(TextRole::Overline)
                .tone(TextTone::Muted),
        )
        .text_color(Colors::of(cx).muted)
}

/// Top-level conversations, most recent first. Helpers a conversation
/// started show inside it.
pub fn recent(threads: &[Thread]) -> Vec<&Thread> {
    let mut list: Vec<&Thread> = threads.iter().filter(|t| t.parent.is_none()).collect();
    list.sort_by_key(|t| std::cmp::Reverse(last_activity(t)));
    list
}

fn last_activity(thread: &Thread) -> u64 {
    thread.messages.last().map_or(0, |m| m.at)
}

impl Render for ChatArea {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let open = self
            .open
            .filter(|id| self.gateway.read(cx).snapshot.thread(*id).is_some())
            .and_then(|id| self.views.get(&id).cloned());
        let body: AnyElement = match open {
            Some(view) => view.into_any_element(),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(c.canvas)
                .child(
                    future_css_gpui::components::EmptyState::new(
                        "no-conversation",
                        "No conversation open",
                    )
                    .icon(IconName::Send)
                    .description("Pick one from the list, or start a new chat."),
                )
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .child(self.list(cx))
            .child(div().flex_1().min_w_0().h_full().child(body))
    }
}
