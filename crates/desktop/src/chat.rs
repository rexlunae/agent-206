//! Chat: every conversation in a list beside the one that is open.
mod actions;
pub mod composer;
pub mod conversation;
mod helper_card;
mod list;
mod message;
pub mod timing;

use crate::pages::Shell;
use crate::places::Place;
use crate::ui::Colors;
use a206_core::{Command, Id, Mode, ModelKey, Reply};
use conversation::Conversation;
use future_css_gpui::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Entity, Window, div};
use list::Show;
use std::collections::HashMap;

pub use actions::delete;
pub use conversation::state_of;
pub use list::recent;

/// The Chat area: the conversation list and the open conversation.
pub struct ChatArea {
    shell: Shell,
    filter: Entity<InputState>,
    show: Show,
    open: Option<Id>,
    /// Each conversation opened keeps its view, and with it its draft.
    views: HashMap<Id, Entity<Conversation>>,
}

impl ChatArea {
    pub fn new(shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        Self {
            shell,
            filter,
            show: Show::default(),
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
            let snapshot = &self.shell.gateway.read(cx).snapshot;
            recent(&snapshot.threads).first().map(|t| t.id)
        });
        self.open = id;
        if let Some(id) = id {
            let shell = self.shell.clone();
            let view = self
                .views
                .entry(id)
                .or_insert_with(|| cx.new(|cx| Conversation::new(id, shell, window, cx)))
                .clone();
            view.update(cx, |view, cx| view.focus_composer(window, cx));
        }
        cx.notify();
    }

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let command = Command::CreateThread {
            title: "New conversation".to_owned(),
            mode: Mode::Chat,
        };
        self.shell
            .start("Starting a conversation", command, window, cx);
    }
}

/// Start a conversation that `model` answers in, and open it.
pub fn start_with(shell: &Shell, model: ModelKey, window: &mut Window, cx: &mut App) {
    let command = Command::CreateThread {
        title: "New conversation".to_owned(),
        mode: Mode::Chat,
    };
    let (shell, handle) = (shell.clone(), window.window_handle());
    let doing = "Starting a conversation";
    shell.gateway.clone().update(cx, |gateway, cx| {
        gateway.call(doing, command, cx, move |gateway, result, cx| {
            let Ok(Reply::Thread(thread)) = result else {
                return;
            };
            let id = thread.id;
            let command = Command::ConfigureThread {
                id,
                mode: thread.mode,
                model: Some(model),
                subagent_models: thread.subagent_models,
            };
            // It is there even when the model was refused; the banner says so.
            gateway.call("Changing the model", command, cx, move |_, _, cx| {
                cx.defer(move |cx| {
                    handle
                        .update(cx, |_, window, cx| {
                            shell.go(Place::Chat(Some(id)), window, cx);
                        })
                        .ok();
                });
            });
        });
    });
}

impl Render for ChatArea {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::of(cx);
        let open = self
            .open
            .filter(|id| self.shell.gateway.read(cx).snapshot.thread(*id).is_some())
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
