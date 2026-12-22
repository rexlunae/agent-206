//! The Chat area: every conversation listed in its own pane beside the one
//! that is open, and the page shown before one is chosen.
use crate::{PageColumn, State, View, dispatch, route::Route, use_snapshot};
use a206_core::{Command, Mode, RunState, Snapshot};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// One row of the conversation list. It holds nothing that changes while a
/// reply streams, so a streamed token renders no row.
#[derive(Debug, Clone, PartialEq)]
struct Listed {
    id: Uuid,
    title: String,
    /// The conversation's mode or persistent agent name.
    actor: String,
    /// The selected model's display name, if listed in the snapshot catalog.
    model: Option<String>,
    /// The conversation that delegated it, by title.
    delegated_from: Option<String>,
    /// How many conversations it delegated.
    helpers: usize,
    status: Status,
    /// Where it is among the pinned conversations, if the user pinned it.
    pinned: Option<usize>,
}

/// What a conversation needs or is doing, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// An approval or a question is waiting on the user.
    Waiting,
    Running,
    Failed,
    /// Its last reply was stopped before it finished.
    Stopped,
    /// Its last reply finished.
    Finished,
    /// Nothing has run yet.
    Idle,
}

impl Status {
    /// The state in words, read after the title.
    fn word(self) -> &'static str {
        match self {
            Self::Waiting => "needs you",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Finished => "finished",
            Self::Idle => "idle",
        }
    }

    /// The state drawn: a small colored badge, so the list reads at a glance.
    fn glyph(self) -> Element {
        let (tone, icon) = match self {
            Self::Waiting => (BadgeTone::Warning, IconName::Bell),
            Self::Running => (BadgeTone::Accent, IconName::Play),
            Self::Failed => (BadgeTone::Danger, IconName::Error),
            Self::Stopped => (BadgeTone::Neutral, IconName::Stop),
            Self::Finished => (BadgeTone::Success, IconName::Check),
            Self::Idle => (BadgeTone::Neutral, IconName::Sparkles),
        };
        rsx! { Badge { tone, count: true, square: true,
            if self == Self::Running {
                Spinner { size: SpinnerSize::Xs, tone: SpinnerTone::Current, label: SpinnerLabel::Decorative }
            } else {
                Icon { name: icon, size: IconSize::Sm }
            }
        } }
    }
}

fn status(thread: &a206_core::Thread) -> Status {
    if !thread.approvals.is_empty()
        || !thread.prompts.is_empty()
        || !thread.folder_requests.is_empty()
    {
        Status::Waiting
    } else {
        match thread.state {
            RunState::Running | RunState::Cancelling => Status::Running,
            RunState::Failed => Status::Failed,
            RunState::Cancelled => Status::Stopped,
            RunState::Complete => Status::Finished,
            RunState::Idle => Status::Idle,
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
            actor: thread
                .agent
                .as_ref()
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| thread.mode.label().to_owned()),
            model: thread
                .model
                .as_ref()
                .and_then(|key| snapshot.model(key))
                .map(|info| info.name.clone()),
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
            pinned: snapshot
                .settings
                .pinned_threads
                .iter()
                .position(|pinned| *pinned == thread.id),
        })
        .collect()
}

/// Pin conversation `id` to the top of the list, or unpin it, for every
/// client of the gateway.
pub(crate) fn toggle_pin(state: State, id: Uuid) {
    let existing: std::collections::BTreeSet<Uuid> = state
        .data
        .peek()
        .threads
        .iter()
        .map(|thread| thread.id)
        .collect();
    state.save_settings(|settings| toggled(&mut settings.pinned_threads, id, &existing));
}

/// `pins` with `id` pinned first, or taken out if it was pinned. Pins of
/// conversations that no longer exist are dropped on the way.
fn toggled(pins: &mut Vec<Uuid>, id: Uuid, existing: &std::collections::BTreeSet<Uuid>) {
    let was_pinned = pins.contains(&id);
    pins.retain(|pinned| *pinned != id && existing.contains(pinned));
    if !was_pinned {
        pins.insert(0, id);
    }
}

/// The pinned rows of `rows` in the order they were pinned, then the rest.
fn pinned_first(rows: Vec<Listed>) -> (Vec<Listed>, Vec<Listed>) {
    let (mut pinned, rest): (Vec<Listed>, Vec<Listed>) =
        rows.into_iter().partition(|row| row.pinned.is_some());
    pinned.sort_by_key(|row| row.pinned);
    (pinned, rest)
}

/// The rows to show: those whose title holds `query`, without delegated
/// conversations unless `delegated` or the query asks for one by name.
fn matching(all: &[Listed], query: &str, delegated: bool) -> Vec<Listed> {
    let query = query.trim().to_lowercase();
    all.iter()
        // A pinned conversation is listed even if it was delegated.
        .filter(|row| {
            delegated || !query.is_empty() || row.delegated_from.is_none() || row.pinned.is_some()
        })
        .filter(|row| row.title.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

/// The layout of the Chat area: the conversation list beside whichever
/// conversation, or none, the address names.
#[component]
pub(crate) fn Area() -> Element {
    // Columns, as in Settings: in a narrow window the list lies across the
    // top and the conversation keeps the full width under it.
    rsx! { AppColumns {
        ConversationPane {}
        AppMain { Outlet::<Route> {} }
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
        .filter(|row| row.delegated_from.is_some() && row.pinned.is_none())
        .count();
    let none_match = rows.is_empty();
    let (pinned, rows) = pinned_first(rows);
    let open = match route {
        Route::Chat { id, .. } => Some(id),
        _ => None,
    };
    // The shell's palette, where there is a shell.
    let palette = try_use_context::<crate::palette::Open>();
    rsx! { Pane { title: "Conversations", fixed: true,
        tools: rsx! {
            // Starting a conversation and finding one, above the list they act on.
            Cluster { gap: ClusterGap::S2,
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary,
                    availability: Availability::enabled_when(state.ready()),
                    onclick: move |_| dispatch(state, Command::CreateThread { title: "New conversation".into(), mode: Mode::Chat }),
                    Icon { name: IconName::Plus, size: IconSize::Sm } "New chat" }
                if let Some(crate::palette::Open(mut palette)) = palette {
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, title: "Go to a page or conversation, or run an action · Ctrl+K",
                        aria_keyshortcuts: "Control+K Meta+K",
                        onclick: move |_| palette.set(true),
                        Icon { name: IconName::Search, size: IconSize::Sm } "Search" }
                }
            }
            Search { label: name!("Filter conversations by title"), placeholder: "Filter by title",
                value: ReadSignal::from(query), oninput: move |typed| query.set(typed) }
            if hidden > 0 {
                Cluster { gap: ClusterGap::S1,
                    Tag { pressed: delegated(), onchange: move |on| delegated.set(on), "Show delegated ({hidden})" }
                }
            }
        },
        PaneBody {
            if none_match {
                Text { tone: TextTone::Muted, if all.is_empty() { "No conversations yet. Start one with New chat." } else { "No conversation matches this title." } }
            }
            if !pinned.is_empty() {
                Stack { gap: StackGap::S1,
                    Text { tag: HtmlTag::H2, utilities: vec![Utility::Overline], "Pinned" }
                    List { dense: true, aria_label: "Pinned conversations",
                        for row in pinned {
                            ConversationRow { key: "{row.id}", current: open == Some(row.id), row }
                        }
                    }
                    if !rows.is_empty() { Text { tag: HtmlTag::H2, utilities: vec![Utility::Overline], "All conversations" } }
                }
            }
            List { dense: true,
                for row in rows {
                    ConversationRow { key: "{row.id}", current: open == Some(row.id), row }
                }
            }
        }
    } }
}

/// One row: the state badge, title, and concise mode/model subtitle.
#[component]
fn ConversationRow(row: Listed, current: bool) -> Element {
    let mut said = row.status.word().to_owned();
    if let Some(parent) = &row.delegated_from {
        said.push_str(&format!(", delegated by {parent}"));
    }
    if row.pinned.is_some() {
        said.push_str(", pinned");
    }
    match row.helpers {
        0 => {}
        1 => said.push_str(", delegated 1 conversation"),
        n => said.push_str(&format!(", delegated {n} conversations")),
    }
    let subtitle = match &row.model {
        Some(model) => format!("{} · {model}", row.actor),
        None => row.actor.clone(),
    };
    let trailing = if row.delegated_from.is_some() {
        Some(rsx! { Icon { name: IconName::ArrowEnd, size: IconSize::Sm } })
    } else if row.helpers > 0 {
        Some(rsx! { Badge { tone: BadgeTone::Neutral, count: true, "{row.helpers}" } })
    } else if row.pinned.is_some() {
        Some(rsx! { Icon { name: IconName::Pin, size: IconSize::Sm } })
    } else {
        None
    };
    rsx! { ListItem { current,
        action: ListAction::Link(Route::chat(row.id).to_string()),
        leading: row.status.glyph(),
        leading_label: AccessibleName::try_from(said).ok(),
        headline_clipped: Clipped::lines(row.title.clone(), 1),
        supporting_clipped: Clipped::lines(subtitle, 1),
        trailing,
        trailing_decorative: true,
    } }
}

/// The Chat area before a conversation is chosen: start one, or find a
/// message in any of them.
#[component]
pub(crate) fn Start() -> Element {
    let state = use_context::<State>();
    rsx! { View { icon: Route::Conversations {}.icon(), title: Route::Conversations {}.label().to_string(),
        PageColumn {
            crate::app_requests::RequestsOnPage {}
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
        }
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
    fn pinned_conversations_come_first_in_the_order_they_were_pinned() {
        let parent = Thread::new("Plan the release".to_string(), Mode::Chat);
        let mut child = Thread::new("Check the changelog".to_string(), Mode::Chat);
        child.parent = Some(parent.id);
        let other = Thread::new("Lunch".to_string(), Mode::Chat);
        let mut snapshot = crate::empty_snapshot();
        // The delegated one was pinned last, so it is first; a pin whose
        // conversation is gone is ignored.
        snapshot.settings.pinned_threads = vec![child.id, Uuid::new_v4(), parent.id];
        snapshot.threads = vec![parent, child, other];
        let all = listed(&snapshot);
        let (pinned, rest) = pinned_first(matching(&all, "", false));
        let titles = |rows: &[Listed]| rows.iter().map(|row| row.title.clone()).collect::<Vec<_>>();
        // Pinned, a delegated conversation is listed without the toggle.
        assert_eq!(titles(&pinned), ["Check the changelog", "Plan the release"]);
        assert_eq!(titles(&rest), ["Lunch"]);
        // Its row says it is pinned.
        assert!(rendered(pinned).contains(", pinned"));
    }

    #[test]
    fn pinning_puts_a_conversation_first_and_unpinning_takes_it_out() {
        let (a, b, gone) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let existing = [a, b].into_iter().collect();
        let mut pins = vec![gone, a];
        toggled(&mut pins, b, &existing);
        assert_eq!(pins, [b, a], "pinned first, and the missing one dropped");
        toggled(&mut pins, a, &existing);
        assert_eq!(pins, [b]);
    }

    #[test]
    fn a_question_outranks_a_running_reply_in_a_rows_status() {
        let mut thread = Thread::new("Ask".to_string(), Mode::Chat);
        assert_eq!(status(&thread), Status::Idle);
        thread.state = RunState::Complete;
        assert_eq!(status(&thread), Status::Finished);
        thread.state = RunState::Cancelled;
        assert_eq!(status(&thread), Status::Stopped);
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

    fn rendered(rows: Vec<Listed>) -> String {
        #[component]
        fn Rows(rows: Vec<Listed>) -> Element {
            rsx! { List { dense: true,
                for row in rows { ConversationRow { key: "{row.id}", current: false, row } }
            } }
        }
        let mut dom = VirtualDom::new_with_props(Rows, RowsProps { rows });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn each_conversation_shows_its_state_title_and_actor_summary() {
        let mut all = rows();
        all[1].status = Status::Waiting;
        let model_name = format!("model-{}", Uuid::new_v4().simple());
        all[1].model = Some(model_name.clone());
        let html = rendered(all);
        assert!(html.contains("fc-list--dense"), "{html}");
        assert!(html.contains("fc-list__supporting"), "{html}");
        assert!(html.contains(&format!("Chat · {model_name}")), "{html}");
        // The state is a colored badge, hidden from screen readers, and said in
        // words inside the link after the title.
        assert!(html.contains("fc-badge--warning"), "{html}");
        assert!(
            html.contains(">Plan the release<span class=\"fc-u-visually-hidden\">, needs you, delegated 1 conversation</span>"),
            "{html}"
        );
        assert!(
            html.contains(">Check the changelog<span class=\"fc-u-visually-hidden\">, idle, delegated by Plan the release</span>"),
            "{html}"
        );
        // A title cut to fit keeps its full text where the pointer finds it.
        assert!(html.contains("title=\"Check the changelog\""), "{html}");
    }

    #[test]
    fn a_running_conversation_spins_and_a_finished_one_is_checked() {
        let mut all = rows();
        all[0].status = Status::Running;
        all[1].status = Status::Finished;
        let html = rendered(all);
        assert!(html.contains("fc-spinner"), "{html}");
        assert!(html.contains("fc-badge--accent"), "{html}");
        assert!(html.contains("fc-badge--success"), "{html}");
        assert!(html.contains(", running"), "{html}");
        assert!(html.contains(", finished"), "{html}");
    }
}
