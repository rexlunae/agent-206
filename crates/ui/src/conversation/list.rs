//! The Chat area: every conversation listed in its own pane beside the one
//! that is open, and the page shown before one is chosen.
use crate::{PageBar, State, dispatch, route::Route, use_snapshot};
use a206_core::{Command, Mode, RunState, Snapshot};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// One row of the conversation list. It holds nothing that changes while a
/// reply streams, so a streamed token renders no row.
#[derive(Debug, Clone, PartialEq)]
struct Listed {
    id: Uuid,
    title: String,
    mode: &'static str,
    /// The project it works in, by name.
    project: Option<String>,
    /// The conversation that delegated it, by title.
    delegated_from: Option<String>,
    /// How many conversations it delegated.
    helpers: usize,
    status: Status,
}

/// What a conversation needs or is doing, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// An approval or a question is waiting on the user.
    Waiting,
    Running,
    Failed,
    Quiet,
}

fn status(thread: &a206_core::Thread) -> Status {
    if !thread.approvals.is_empty() || !thread.prompts.is_empty() {
        Status::Waiting
    } else {
        match thread.state {
            RunState::Running => Status::Running,
            RunState::Failed => Status::Failed,
            RunState::Idle | RunState::Complete | RunState::Cancelled => Status::Quiet,
        }
    }
}

/// Every conversation, newest first.
fn listed(snapshot: &Snapshot) -> Vec<Listed> {
    snapshot
        .threads
        .iter()
        .rev()
        .map(|thread| Listed {
            id: thread.id,
            title: thread.title.clone(),
            mode: thread.mode.label(),
            project: thread
                .project
                .and_then(|id| snapshot.projects.iter().find(|p| p.id == id))
                .map(|p| p.name.clone()),
            delegated_from: thread
                .parent
                .and_then(|parent| snapshot.thread(parent))
                .map(|parent| parent.title.clone()),
            helpers: snapshot
                .threads
                .iter()
                .filter(|other| other.parent == Some(thread.id))
                .count(),
            status: status(thread),
        })
        .collect()
}

/// The rows to show: those whose title holds `query`, without delegated
/// conversations unless `delegated` or the query asks for one by name.
fn matching(all: &[Listed], query: &str, delegated: bool) -> Vec<Listed> {
    let query = query.trim().to_lowercase();
    all.iter()
        .filter(|row| delegated || !query.is_empty() || row.delegated_from.is_none())
        .filter(|row| row.title.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

/// The layout of the Chat area: the conversation list beside whichever
/// conversation, or none, the address names.
#[component]
pub(crate) fn Area() -> Element {
    rsx! { div { class: "a206-chat-area",
        Split { label: name!("Conversation list width"), default_value: 24.0, min: 14.0, max: 42.0,
            primary: rsx! { ConversationPane {} },
            secondary: rsx! { div { class: "a206-chat-main", Outlet::<Route> {} } }
        }
    } }
}

/// Every conversation, filtered by title, with what each is doing.
#[component]
fn ConversationPane() -> Element {
    let state = use_context::<State>();
    let route = use_route::<Route>();
    let all = use_snapshot(listed);
    let mut query = use_signal(String::new);
    let mut delegated = use_signal(|| false);
    let all = all.read();
    let rows = matching(&all, &query.read(), delegated());
    let hidden = all
        .iter()
        .filter(|row| row.delegated_from.is_some())
        .count();
    let open = match route {
        Route::Chat { id, .. } => Some(id),
        _ => None,
    };
    rsx! { aside { class: "a206-list-pane", aria_label: "Conversations",
        div { class: "a206-list-head",
            h2 { class: "a206-list-heading", "Conversations" }
            IconButton { icon: IconName::Plus, label: name!("New chat"), size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                availability: Availability::enabled_when(state.ready()),
                onclick: move |_| dispatch(state, Command::CreateThread { title: "New conversation".into(), mode: Mode::Chat }) }
        }
        Search { label: name!("Filter conversations by title"), placeholder: "Filter by title",
            value: ReadSignal::from(query), oninput: move |typed| query.set(typed) }
        if hidden > 0 {
            div { class: "a206-list-filters",
                Tag { pressed: delegated(), onchange: move |on| delegated.set(on), "Show delegated ({hidden})" }
            }
        }
        div { class: "a206-list-scroll",
            if rows.is_empty() {
                Text { tone: TextTone::Muted, if all.is_empty() { "No conversations yet. Start one with New chat." } else { "No conversation matches this title." } }
            }
            List {
                for row in rows {
                    ConversationRow { key: "{row.id}", current: open == Some(row.id), row }
                }
            }
        }
    } }
}

#[component]
fn ConversationRow(row: Listed, current: bool) -> Element {
    let place = match (&row.delegated_from, &row.project) {
        (Some(parent), _) => format!("{} · from {parent}", row.mode),
        (None, Some(project)) => format!("{} · {project}", row.mode),
        (None, None) => row.mode.to_owned(),
    };
    let helpers = match row.helpers {
        0 => String::new(),
        1 => " · 1 delegated".to_owned(),
        n => format!(" · {n} delegated"),
    };
    rsx! { ListItem { current,
        action: ListAction::Link(Route::Chat { id: row.id, split: None, message: None }.to_string()),
        leading: rsx! { Icon { name: if row.delegated_from.is_some() { IconName::ArrowEnd } else { IconName::Sparkles }, size: IconSize::Sm } },
        headline: rsx! { span { class: "a206-list-title", "{row.title}" } },
        supporting: rsx! { "{place}{helpers}" },
        trailing: match row.status {
            Status::Waiting => Some(rsx! { Badge { tone: BadgeTone::Warning, dot: true, "Needs you" } }),
            Status::Running => Some(rsx! { Badge { tone: BadgeTone::Accent, dot: true, "Running" } }),
            Status::Failed => Some(rsx! { Badge { tone: BadgeTone::Danger, dot: true, "Failed" } }),
            Status::Quiet => None,
        }
    } }
}

/// The Chat area before a conversation is chosen: start one, or find a
/// message in any of them.
#[component]
pub(crate) fn Start() -> Element {
    let state = use_context::<State>();
    rsx! { section { class: "a206-page",
        PageBar { icon: Route::Conversations {}.icon(), title: Route::Conversations {}.label().to_string() }
        div { class: "a206-page-scroll", div { class: "a206-page-inner",
            EmptyState { title: rsx! { "Choose a conversation" },
                body: rsx! { "Pick one from the list, or start a new one. Each conversation keeps its own model, mode and tool grants." },
                icon: rsx! { Icon { name: IconName::Sparkles } },
                actions: rsx! {
                    Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(state.ready()),
                        onclick: move |_| dispatch(state, Command::CreateThread { title: "New conversation".into(), mode: Mode::Chat }),
                        Icon { name: IconName::Plus, size: IconSize::Sm } "New chat" }
                }
            }
            Card { CardHeader { CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Search, size: IconSize::Sm } "Search messages" } } }
                CardBody { crate::search::MessageSearch {} } }
        } }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Thread;

    fn rows() -> Vec<Listed> {
        let parent = Thread::new("Plan the release".to_string(), Mode::Chat);
        let mut child = Thread::new("Check the changelog".to_string(), Mode::Chat);
        child.parent = Some(parent.id);
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![parent, child];
        listed(&snapshot)
    }

    #[test]
    fn delegated_conversations_stay_out_of_the_list_until_asked_for() {
        let all = rows();
        // Newest first, and the parent counts what it delegated.
        assert_eq!(all[0].title, "Check the changelog");
        assert_eq!(all[0].delegated_from.as_deref(), Some("Plan the release"));
        assert_eq!(all[1].helpers, 1);
        let titles = |query: &str, delegated: bool| -> Vec<String> {
            matching(&all, query, delegated)
                .into_iter()
                .map(|row| row.title)
                .collect()
        };
        assert_eq!(titles("", false), ["Plan the release"]);
        assert_eq!(titles("", true).len(), 2);
        // A title typed in full finds a delegated conversation without the toggle.
        assert_eq!(titles("  CHANGELOG ", false), ["Check the changelog"]);
        assert!(titles("no such title", true).is_empty());
    }

    #[test]
    fn a_question_outranks_a_running_reply_in_a_rows_status() {
        let mut thread = Thread::new("Ask".to_string(), Mode::Chat);
        assert_eq!(status(&thread), Status::Quiet);
        thread.state = RunState::Running;
        assert_eq!(status(&thread), Status::Running);
        thread.state = RunState::Failed;
        assert_eq!(status(&thread), Status::Failed);
        // A reply that asked a question is still running, and needs the user.
        thread.state = RunState::Running;
        thread.prompts = vec![a206_core::UserPrompt {
            id: Uuid::new_v4(),
            call: Uuid::new_v4().to_string(),
            question: "Which branch?".to_string(),
            choices: vec![],
            other: true,
            requested_at: 1,
        }];
        assert_eq!(status(&thread), Status::Waiting);
    }
}
