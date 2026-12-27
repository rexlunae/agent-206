//! Chat: every conversation in a list beside the one that is open.
pub mod actions;
pub mod composer;
pub mod conversation;
pub mod helper_card;
mod list;
mod message;
pub mod timing;

use crate::pages::Shell;
use crate::places::Place;
use crate::ui::Colors;
use crate::waiting::RequestsAt;
use a206_core::{Command, ErrorKind, ErrorReport, Id, MessageHit, Mode, ModelKey, Reply, app};
use composer::Draft;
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

/// State of a cross-conversation message search (`Command::SearchMessages`).
#[derive(Clone, Default)]
pub(super) enum SearchState {
    #[default]
    Idle,
    Searching(String),
    Hits {
        query: String,
        hits: Vec<MessageHit>,
    },
    Failed(ErrorReport),
}

/// The Chat area: the conversation list and the open conversation.
pub struct ChatArea {
    shell: Shell,
    filter: Entity<InputState>,
    search: Entity<InputState>,
    search_state: SearchState,
    search_seq: u64,
    show: Show,
    open: Option<Id>,
    requests: Entity<RequestsAt>,
    /// Each conversation opened keeps its view, and with it its draft.
    views: HashMap<Id, Entity<Conversation>>,
    /// The drafts of conversations not opened since the window came back to
    /// this gateway.
    kept: Drafts,
}

/// What is written and not sent, by conversation.
pub type Drafts = HashMap<Id, Draft>;

impl ChatArea {
    pub fn new(shell: Shell, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search messages"));
        cx.subscribe_in(
            &search,
            window,
            |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::PressEnter { .. } => this.run_search(cx),
                InputEvent::Change => {
                    if this.search.read(cx).value().trim().is_empty() {
                        this.clear_search(cx);
                    } else {
                        cx.notify();
                    }
                }
                _ => {}
            },
        )
        .detach();
        cx.observe(&shell.gateway, |_, _, cx| cx.notify()).detach();
        let requests =
            cx.new(|cx| RequestsAt::new(shell.clone(), Some(app::Place::Conversations), cx));
        Self {
            shell,
            filter,
            search,
            search_state: SearchState::Idle,
            search_seq: 0,
            show: Show::default(),
            open: None,
            requests,
            views: HashMap::new(),
            kept: Drafts::new(),
        }
    }

    /// Everything written and not sent.
    pub fn drafts(&self, cx: &App) -> Drafts {
        let written = self.views.iter().filter_map(|(id, view)| {
            let draft = view.read(cx).draft(cx);
            draft.map(|draft| (*id, draft))
        });
        self.kept.clone().into_iter().chain(written).collect()
    }

    /// Have each conversation of `drafts` open with what was written there.
    pub fn keep(&mut self, drafts: Drafts) {
        self.kept = drafts;
    }

    /// The view of conversation `id`, which it keeps from the first time.
    fn view(
        &mut self,
        id: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Conversation> {
        if let Some(view) = self.views.get(&id) {
            return view.clone();
        }
        let shell = self.shell.clone();
        let view = cx.new(|cx| Conversation::new(id, shell, window, cx));
        if let Some(draft) = self.kept.remove(&id) {
            view.update(cx, |view, cx| view.write(draft, window, cx));
        }
        self.views.insert(id, view.clone());
        view
    }

    /// Send `text` to conversation `id`. What is not sent waits in its
    /// message box.
    pub fn say(&mut self, id: Id, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.view(id, window, cx)
            .update(cx, |view, cx| view.say(text, window, cx));
    }

    pub(super) fn run_search(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        if query.is_empty() || !self.shell.gateway.read(cx).ready() {
            return;
        }
        self.search_seq = self.search_seq.wrapping_add(1);
        let seq = self.search_seq;
        self.search_state = SearchState::Searching(query.clone());
        let this = cx.entity().downgrade();
        let q = query.clone();
        self.shell.gateway.update(cx, |gateway, cx| {
            gateway.call(
                "Searching messages",
                Command::SearchMessages {
                    query,
                    limit: a206_core::search::MAX_HITS,
                },
                cx,
                move |_, result, cx| {
                    this.update(cx, |chat, cx| {
                        if chat.search_seq != seq {
                            return;
                        }
                        chat.search_state = match result {
                            Ok(Reply::Messages(hits)) => SearchState::Hits { query: q, hits },
                            Ok(_) => SearchState::Failed(ErrorReport::new(
                                ErrorKind::Protocol,
                                "Unexpected search response.",
                            )),
                            Err(report) => SearchState::Failed(report),
                        };
                        cx.notify();
                    })
                    .ok();
                },
            );
        });
        cx.notify();
    }

    pub(super) fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search_seq = self.search_seq.wrapping_add(1);
        self.search_state = SearchState::Idle;
        cx.notify();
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
            let view = self.view(id, window, cx);
            view.update(cx, |view, cx| view.focus_composer(window, cx));
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn found(&self, cx: &App) -> Option<Id> {
        let view = self.open.and_then(|id| self.views.get(&id))?;
        view.read(cx).found
    }

    /// Show `message` of the open conversation.
    pub fn reveal(&mut self, message: Id, cx: &mut Context<Self>) {
        if let Some(view) = self.open.and_then(|id| self.views.get(&id)) {
            view.update(cx, |view, cx| view.reveal(message, cx));
        }
    }
}

/// Start a conversation, and open it.
pub fn new(shell: &Shell, window: &mut Window, cx: &mut App) {
    let command = Command::CreateThread {
        title: "New conversation".to_owned(),
        mode: Mode::Chat,
    };
    shell.start("Starting a conversation", command, window, cx);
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
        let mut req_targets = vec![(app::Place::Conversations, None)];
        if let Some(id) = self.open {
            req_targets.push((app::Place::Conversation, Some(id.to_string())));
        }
        self.requests.update(cx, |requests, cx| {
            requests.set_targets(req_targets, cx);
        });
        div().size_full().flex().child(self.list(cx)).child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(self.requests.clone())
                .child(div().flex_1().min_h_0().child(body)),
        )
    }
}
