//! A conversation workspace: one conversation, or several side by side, each
//! with its transcript and composer, and an inspector beside a single one.
use crate::{
    State, dispatch,
    route::{Columns, Route},
};
use a206_core::{Catalog, Command, ImageAttachment, ModelInfo, Snapshot, TextAttachment, Thread};
use dioxus::dioxus_core::current_scope_id;
use fc_dioxus::prelude::*;
use std::collections::HashMap;
use uuid::Uuid;
mod composer;
mod inspector;
mod messages;
#[cfg(test)]
mod typing_tests;
pub(crate) use messages::run_status;

/// What a conversation's composer holds but has not sent. The composer edits
/// these signals directly, so typing copies nothing; they belong to [`Drafts`],
/// not to the composer, so the draft outlives it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Draft {
    pub(crate) text: Signal<String>,
    pub(crate) attachments: Signal<Vec<TextAttachment>>,
    /// Images the gateway has stored for this message.
    pub(crate) images: Signal<Vec<ImageAttachment>>,
}
impl Draft {
    pub(crate) fn is_empty(&self) -> bool {
        self.text.read().trim().is_empty()
            && self.attachments.read().is_empty()
            && self.images.read().is_empty()
    }
}
/// Unsent drafts by conversation for the life of the client, so adding or
/// closing a column, which remounts the conversations, or leaving the page
/// keeps them. Each draft's signals belong to the component that provides
/// this, which outlives every composer.
#[derive(Clone, Copy)]
pub(crate) struct Drafts {
    owner: ScopeId,
    all: CopyValue<HashMap<Uuid, Draft>>,
}
impl Drafts {
    /// Drafts owned by the current component.
    pub(crate) fn new() -> Self {
        Self {
            owner: current_scope_id(),
            all: CopyValue::new(HashMap::new()),
        }
    }
    /// Conversation `id`'s draft, empty until something is typed or attached.
    pub(crate) fn of(self, id: Uuid) -> Draft {
        let mut all = self.all;
        *all.write().entry(id).or_insert_with(|| Draft {
            text: Signal::new_in_scope(String::new(), self.owner),
            attachments: Signal::new_in_scope(Vec::new(), self.owner),
            images: Signal::new_in_scope(Vec::new(), self.owner),
        })
    }
    /// Empties and forgets every draft, including one a composer still shows.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn clear(self) {
        let mut all = self.all;
        for (_, draft) in all.write().drain() {
            let Draft {
                mut text,
                mut attachments,
                mut images,
            } = draft;
            text.set(String::new());
            attachments.set(Vec::new());
            images.set(Vec::new());
        }
    }
}

/// A conversation's model and its provider's catalog, as the snapshot lists
/// them; either is `None` when not chosen or no longer listed.
pub(crate) struct Selected<'a> {
    pub(crate) model: Option<&'a ModelInfo>,
    pub(crate) catalog: Option<&'a Catalog>,
}
impl<'a> Selected<'a> {
    pub(crate) fn of(snapshot: &'a Snapshot, thread: &Thread) -> Self {
        let key = thread.model.as_ref();
        Self {
            model: key.and_then(|key| snapshot.model(key)),
            catalog: key.and_then(|key| snapshot.catalog(key.provider)),
        }
    }
    /// The share of the model's reported context limit, in percent, that the
    /// conversation's last request used; unknown without both numbers.
    pub(crate) fn context_used(&self, thread: &Thread) -> Option<f64> {
        let limit = self.model.and_then(|m| m.context_limit)?;
        let used = thread.usage.as_ref().and_then(|u| u.input_tokens)?;
        (limit > 0).then_some(used as f64 / limit as f64 * 100.0)
    }
}

/// A byte count in B, KiB or MiB.
fn size_label(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.0} KiB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
    }
}

/// The conversation `id`, with the conversations `split` names beside it
/// and `message` marked.
#[component]
pub(crate) fn Workspace(id: Uuid, split: Option<Columns>, message: Option<Uuid>) -> Element {
    let state = use_context::<State>();
    let snapshot = state.data.read();
    let Some(thread) = snapshot.thread(id).cloned() else {
        return rsx! { MissingConversation {} };
    };
    let beside = split.as_ref().map(|c| c.beside(id)).unwrap_or_default();
    let shown: Vec<Thread> = beside
        .iter()
        .filter_map(|other| snapshot.thread(*other))
        .cloned()
        .collect();
    let missing = beside.len() - shown.len();
    let shown_ids: Vec<Uuid> = shown.iter().map(|t| t.id).collect();
    rsx! {
        WorkspaceHeader { thread: thread.clone(), shown: shown.clone() }
        if missing > 0 {
            Alert { title: rsx! { if missing == 1 { "A conversation beside this one is unavailable" } else { "{missing} conversations beside this one are unavailable" } },
                "It may have been removed or belong to another gateway.",
                LinkButton { href: columns(id, shown_ids).to_string(), variant: ButtonVariant::Ghost, if shown.is_empty() { "Close split view" } else { "Close the unavailable columns" } }
            }
        }
        if message.is_some_and(|message| !thread.messages.iter().any(|m| m.id == message)) {
            Alert { title: rsx! { "Message unavailable" }, "That message is no longer in this conversation.",
                LinkButton { href: Route::Chat { id, split: split.clone(), message: None }.to_string(), variant: ButtonVariant::Ghost, "Show the whole conversation" }
            }
        }
        div { class: "a206-chat-layout",
            if shown.is_empty() {
                Split { key: "inspector:{thread.id}", label: name!("Conversation and inspector"), default_value: 73.0, min: 45.0, max: 85.0,
                    primary: rsx! { Conversation { key: "{thread.id}", thread: thread.clone(), target: message } },
                    secondary: rsx! { inspector::Inspector { thread } }
                }
            } else {
                SideBySide { first: thread, target: message, rest: shown }
            }
        }
    }
}

/// The workspace with exactly `beside` next to conversation `id`.
fn columns(id: Uuid, beside: Vec<Uuid>) -> Route {
    Route::Chat {
        id,
        split: Columns::of(beside),
        message: None,
    }
}

/// While the gateway loads, or once a conversation is gone.
#[component]
fn MissingConversation() -> Element {
    let state = use_context::<State>();
    if !(state.loaded)() {
        return rsx! { EmptyState { title: rsx! { "Opening conversation" }, body: rsx! { "Waiting for the gateway to load this workspace." } } };
    }
    rsx! { EmptyState { title: rsx! { "Conversation unavailable" }, body: rsx! { "It may have been removed or belong to another gateway." },
        actions: rsx! { LinkButton { href: Route::Conversations {}.to_string(), variant: ButtonVariant::Primary, "All conversations" } }
    } }
}

/// Adding and closing columns beside `thread`, and renaming it.
#[component]
fn WorkspaceHeader(thread: Thread, shown: Vec<Thread>) -> Element {
    let state = use_context::<State>();
    let id = thread.id;
    let shown_ids: Vec<Uuid> = shown.iter().map(|t| t.id).collect();
    let can_add = shown.len() + 1 < Columns::MAX_VISIBLE;
    let snapshot = state.data.read();
    rsx! { Cluster { justify: ClusterJustify::Between, class: "a206-chat-header",
        strong { "Conversations" }
        Cluster { class: "a206-chat-actions",
            if can_add {
                NativeSelect { class: "a206-split-selector", size: InputSize::Sm, aria_label: "Open another conversation beside this one", value: String::new(),
                    onchange: {
                        let shown_ids = shown_ids.clone();
                        move |value: String| {
                            if let Ok(added) = Uuid::parse_str(&value) {
                                let mut ids = shown_ids.clone();
                                ids.push(added);
                                state.navigator.push(columns(id, ids));
                            }
                        }
                    },
                    option { value: "", selected: true, if shown.is_empty() { "Split view…" } else { "Add a column…" } }
                    for other in snapshot.threads.iter().filter(|t| t.id != id && !shown_ids.contains(&t.id)) { option { value: "{other.id}", "{other.title}" } }
                }
            }
            for other in shown.iter() {
                LinkButton { key: "{other.id}", size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                    href: columns(id, shown_ids.iter().copied().filter(|shown| *shown != other.id).collect()).to_string(),
                    "Close {other.title}"
                }
            }
            // Keyed so a new title remounts the field; a key must open its block.
            for title in [thread.title.clone()] {
                RenameTitle { key: "{id}:{title}", id, initial: title }
            }
        }
    } }
}

/// `first` and then each of `rest`, side by side in resizable columns that
/// start with equal shares. `target` is the message to show in `first`.
#[component]
fn SideBySide(first: Thread, target: Option<Uuid>, rest: Vec<Thread>) -> Element {
    let Some((next, after)) = rest.split_first() else {
        return rsx! { Conversation { key: "{first.id}", thread: first, target } };
    };
    // Columns are few, so the count converts to f64 exactly.
    let share = 100.0 / (rest.len() + 1) as f64;
    rsx! {
        Split { key: "columns:{first.id}:{rest.len()}", label: name!("Conversation columns"), default_value: share, min: 15.0, max: 85.0,
            primary: rsx! { Conversation { key: "{first.id}", thread: first.clone(), target } },
            secondary: rsx! { SideBySide { first: next.clone(), target: None, rest: after.to_vec() } }
        }
    }
}

/// One conversation; `target` is a message to scroll to and mark.
#[component]
fn Conversation(thread: Thread, target: Option<Uuid>) -> Element {
    // The composer's pending send and steer; the transcript shows a pending
    // send as running before the gateway reports the run.
    let submitting = use_signal(|| false);
    let steering = use_signal(|| false);
    let running = composer::offers(&thread, submitting(), steering()).running;
    rsx! { Card { as_: CardTag::Div, class: "a206-conversation", aria_label: "Conversation",
        Cluster { justify: ClusterJustify::Between, class: "a206-pane-title", strong { "{thread.title}" } Badge { tone: BadgeTone::Accent, "{thread.mode.label()} · {thread.backend.label()}" } }
        messages::Transcript { thread: thread.clone(), target, running }
        composer::Composer { thread, submitting, steering }
    } }
}

#[component]
fn RenameTitle(id: Uuid, initial: String) -> Element {
    let state = use_context::<State>();
    let mut title = use_signal(|| initial);
    let popover = use_id();
    rsx! {
        Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, popovertarget: "{popover}", "Rename" }
        Popover { id: popover.clone(), title: rsx! { "Rename conversation" },
            Field { label: rsx! { "Conversation title" }, Input { value: ReadSignal::from(title), oninput: move |v| title.set(v) } }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, popovertarget: "{popover}", popovertargetaction: "hide",
                onclick: move |_| dispatch(state, Command::RenameThread { id, title: title() }), "Save title" }
        }
    }
}
