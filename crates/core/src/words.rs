//! What the clients say about the gateway's state: who holds a ticket, what
//! a conversation waits on, what a journal event means. The desktop, web and
//! terminal clients share these words; each chooses its own icons and links.
use crate::app::Place;
use crate::graphs::GraphOwner;
use crate::schedule::Delivery;
use crate::tickets::{
    Actor, AgentBlock, Arrival, LastHeld, Link, Party, Requester, StatusChange, TicketEntry,
    TicketEvent, TicketKind, TicketStatus, TicketSummary, TrailStep, WaitingOn,
};
use crate::watchers::WatcherPost;
use crate::{
    Agents, ApprovalOutcome, Catalog, CodingBackend, DownloadState, EventKind, HookNote, Id,
    PromptOutcome, ProviderConfig, RunState, Snapshot, Thread,
};

/// The color a state is told in; each client has its own shade of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Info,
}
impl Tone {
    pub const ALL: [Self; 6] = [
        Self::Neutral,
        Self::Accent,
        Self::Success,
        Self::Warning,
        Self::Danger,
        Self::Info,
    ];
}

/// Who `party` is, by name where the agent is known.
pub fn party_name(party: &Party, agents: Option<&Agents>) -> String {
    match party {
        Party::User => "You".to_owned(),
        Party::Agent(id) => agents
            .and_then(|agents| agents.get(id))
            .map_or_else(|| id.clone(), |agent| agent.name.clone()),
    }
}

/// Whether a staffed agent can be given a ticket now: not while it is
/// disabled (AGT-007). While the agents are still being read, it is offered
/// and the gateway decides.
pub fn takes_tickets(id: &str, agents: Option<&Agents>) -> bool {
    agents.is_none_or(|agents| agents.get(id).is_some_and(|agent| !agent.disabled))
}

/// Who `party` is, inside a sentence: "you" for the user.
pub fn party_mid(party: &Party, agents: Option<&Agents>) -> String {
    match party {
        Party::User => "you".to_owned(),
        Party::Agent(_) => party_name(party, agents),
    }
}

/// Who asked for a ticket, as a name.
pub fn requester_name(requester: &Requester, agents: Option<&Agents>) -> String {
    match requester {
        Requester::User => "You".to_owned(),
        Requester::Agent(id) => party_name(&Party::Agent(id.clone()), agents),
        Requester::Trigger(_) => "A trigger".to_owned(),
    }
}

/// Beside a ticket: who asked for it (TKT-095).
pub fn asked_by(ticket: &TicketSummary, agents: Option<&Agents>) -> String {
    let who = match &ticket.requester {
        Requester::User => "you".to_owned(),
        Requester::Agent(id) => party_name(&Party::Agent(id.clone()), agents),
        Requester::Trigger(_) => "a trigger".to_owned(),
    };
    format!("Asked for by {who}")
}

/// What a ticket the user holds wants of them (TKT-070).
pub fn wanted(ticket: &TicketSummary) -> &'static str {
    match ticket.status {
        TicketStatus::Review => "Waits for your review",
        TicketStatus::Waiting => "Waits for your answer",
        _ => "Yours to do",
    }
}

/// What an extension that watches tool calls said about one (INT-027).
pub fn hook_note(note: &HookNote) -> String {
    let HookNote {
        extension,
        hook,
        message,
        ..
    } = note;
    format!("Extension {extension}, {hook}: {message}")
}

/// Whose ticket it is, while another holds it for them (TKT-094).
pub fn held_for(ticket: &TicketSummary, agents: Option<&Agents>) -> Option<String> {
    (ticket.owner != ticket.assignee).then(|| format!("For {}", party_mid(&ticket.owner, agents)))
}

/// What the team of the manager called `name` is called.
pub fn team_name(name: &str) -> String {
    format!("{name}’s team")
}

/// How a ticket last changed hands and how long ago (TKT-094).
pub fn last_handoff(last: &LastHeld, now: u64, agents: Option<&Agents>) -> String {
    let ago = format!("{} ago", duration(now.saturating_sub(last.at)));
    match (&last.how, &last.from) {
        (Arrival::AskedUser, Some(from)) => {
            format!("{} asked you {ago}", party_name(from, agents))
        }
        (how, Some(from)) => format!(
            "{} from {} {ago}",
            sentence_case(how.label()),
            party_mid(from, agents)
        ),
        (how, None) => format!("{} {ago}", sentence_case(how.label())),
    }
}

/// `text` with its first letter capitalized.
pub fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// How a messenger notice about a ticket went (TKT-081).
pub fn post_outcome(post: &WatcherPost) -> (Tone, String) {
    let to = &post.destination;
    match &post.delivery {
        Delivery::Sent { .. } => (Tone::Success, format!("Posted to {to}")),
        Delivery::Failed(report) => (
            Tone::Warning,
            format!("Not posted to {to}: {}", report.message),
        ),
        Delivery::Posting => (Tone::Info, format!("Posting to {to}")),
        Delivery::Unrecorded => (
            Tone::Neutral,
            format!("The gateway stopped while posting to {to}; it may not have arrived"),
        ),
    }
}

/// How long `seconds` is, in its largest whole unit.
pub fn duration(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..60 => return "under a minute".to_owned(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

/// What a Waiting ticket waits for, in words.
pub fn waiting_text(on: &WaitingOn) -> String {
    match on {
        WaitingOn::User => "Waiting on you".to_owned(),
        WaitingOn::Tickets(tickets) if tickets.len() == 1 => "Waiting on another ticket".to_owned(),
        WaitingOn::Tickets(tickets) => format!("Waiting on {} tickets", tickets.len()),
        WaitingOn::Outside(what) => format!("Waiting: {what}"),
    }
}

/// Why an agent does not work a ticket it holds.
pub fn held_up(on: Option<&WaitingOn>, blocked: Option<AgentBlock>) -> String {
    match (blocked, on) {
        (Some(AgentBlock::Disabled), _) => "The agent is disabled".to_owned(),
        (Some(AgentBlock::NotStaffed), _) => "The agent is not staffed on its project".to_owned(),
        (None, Some(on)) => waiting_text(on),
        (None, None) => "Waiting".to_owned(),
    }
}

/// The status changes the user can make from `status`. Active is the
/// gateway's to set (TKT-012); cancelling asks for a reason first.
pub fn ticket_moves(status: TicketStatus) -> Vec<(StatusChange, &'static str)> {
    match status {
        TicketStatus::Done | TicketStatus::Cancelled => vec![(StatusChange::Reopen, "Reopen")],
        TicketStatus::Backlog => vec![(StatusChange::Ready, "Ready"), (StatusChange::Done, "Done")],
        TicketStatus::Waiting => vec![
            (StatusChange::Ready, "Ready"),
            (StatusChange::Backlog, "Back to the backlog"),
            (StatusChange::Done, "Done"),
        ],
        // The gateway takes no work under way back to the backlog.
        TicketStatus::Active => vec![
            (StatusChange::Wait(WaitingOn::User), "Waiting on you"),
            (StatusChange::Done, "Done"),
        ],
        TicketStatus::Ready | TicketStatus::Review => vec![
            (StatusChange::Backlog, "Back to the backlog"),
            (StatusChange::Wait(WaitingOn::User), "Waiting on you"),
            (StatusChange::Done, "Done"),
        ],
    }
}

/// How a holder came to it, when, for how long and with what note.
pub fn step_hint(step: &TrailStep, now: u64) -> String {
    let held = match step.held_for {
        Some(seconds) => format!("held {}", duration(seconds)),
        None => format!(
            "holding it for {}",
            duration(now.saturating_sub(step.since))
        ),
    };
    let mut hint = format!("{}, {held}", sentence_case(step.how.label()));
    if let Some(note) = &step.note {
        hint.push_str(&format!(": {note}"));
    }
    hint
}

pub fn actor_name(actor: &Actor, agents: Option<&Agents>) -> String {
    match actor {
        Actor::User => "You".to_owned(),
        Actor::Agent(id) => party_name(&Party::Agent(id.clone()), agents),
        Actor::Gateway => "The gateway".to_owned(),
    }
}

pub fn link_kind(link: &Link) -> &'static str {
    match link {
        Link::WorkItem(_) => "Work item",
        Link::PullRequest(_) => "Pull request",
        Link::Commit(_) => "Commit",
        Link::Url(_) => "Link",
    }
}

/// Whether a ticket of `kind` with `unchecked` criteria left must wait for
/// them before it is Done: a task must; a goal is done when its owner says.
pub fn blocks_done(kind: TicketKind, unchecked: usize) -> bool {
    kind == TicketKind::Task && unchecked > 0
}

/// One history entry in words.
pub fn ticket_entry(entry: &TicketEntry, agents: Option<&Agents>) -> String {
    match &entry.event {
        TicketEvent::Opened => "Opened".to_owned(),
        TicketEvent::Edited { fields } => {
            let fields = fields
                .iter()
                .map(|field| format!("{field:?}").to_lowercase())
                .collect::<Vec<_>>()
                .join(", ");
            format!("Changed its {fields}")
        }
        TicketEvent::Status { to, reason, .. } => match reason {
            Some(reason) => format!("{}: {reason}", to.label()),
            None => format!("Moved to {}", to.label()),
        },
        TicketEvent::Held { to, how, note } => {
            let line = format!(
                "{} to {}",
                sentence_case(how.label()),
                party_mid(to, agents)
            );
            match note {
                Some(note) => format!("{line}: {note}"),
                None => line,
            }
        }
        TicketEvent::Owner { to, .. } => format!("Now owned by {}", party_mid(to, agents)),
        TicketEvent::Comment(text) => format!("Comment: {text}"),
        TicketEvent::CriterionAdded { text, .. } => format!("Added a criterion: {text}"),
        TicketEvent::CriterionRemoved { text, .. } => format!("Removed a criterion: {text}"),
        TicketEvent::Checked { evidence, .. } => format!("Checked a criterion: {evidence}"),
    }
}

/// Whether `thread` has a native run that can be paused now. A conversation
/// being compacted is Running without one.
pub fn pausable(thread: &Thread) -> bool {
    thread.state == RunState::Running
        && thread.backend == CodingBackend::Native
        && thread.compacting.is_none()
        && !thread.paused
}

/// Whether `thread`'s run is paused and can be resumed.
pub fn resumable(thread: &Thread) -> bool {
    thread.state == RunState::Running && thread.backend == CodingBackend::Native && thread.paused
}

/// The message that continues a conversation whose run was stopped.
pub const CONTINUE: &str = "Continue where you stopped.";

/// Whether to offer to continue `thread`, whose run the lock of its sealed
/// environment stopped (ENV-022).
pub fn continuable(thread: &Thread) -> bool {
    thread.stopped_by_lock && !thread.state.is_active()
}

/// The mark on a provider of the main profile where a sealed environment
/// shows it: the environment does not secure it (ENV-018).
pub const NOT_SECURED: &str = "Not secured";

/// Why it is not, in one line.
pub const NOT_SECURED_WHY: &str = "From the main profile: its key and its calls stay with the main vault, outside this environment.";

/// `name`, which names `provider` or a model of it, with the mark if the
/// provider is the main profile's.
pub fn with_mark(provider: &ProviderConfig, name: impl Into<String>) -> String {
    let name = name.into();
    if provider.shared {
        format!("{name} · {NOT_SECURED}")
    } else {
        name
    }
}

/// Whether the earlier messages of `thread` can be summarized now.
pub fn compactable(thread: &Thread) -> bool {
    thread.backend == CodingBackend::Native
        && thread.state != RunState::Running
        && thread.model.is_some()
}

pub fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What `cost` for each token comes to for a million, to four places: what a
/// provider reports has no more to say.
pub fn per_million(cost: f64) -> String {
    let words = format!("{:.4}", cost * 1_000_000.0);
    let (whole, places) = words.split_once('.').unwrap_or((&words, ""));
    // Two places at least, as prices are written.
    let more = places.trim_end_matches('0');
    format!("{whole}.{more:0<2}")
}

/// What is left on the account `catalog` was read from, when its API says.
pub fn balance(catalog: &Catalog) -> Option<String> {
    let units = catalog.balance_currency.as_deref().unwrap_or("units");
    let money = catalog.balance.map(|left| format!("{left:.2} {units}"));
    let tokens = catalog.token_balance;
    money.or_else(|| tokens.map(|left| format!("{left} tokens")))
}

/// A size in its largest unit that is at least one of it.
pub fn bytes(n: u64) -> String {
    const KIB: f64 = 1024.0;
    let size = n as f64;
    match n {
        0..0x400 => format!("{n} B"),
        0x400..0x10_0000 => format!("{:.0} KiB", size / KIB),
        0x10_0000..0x4000_0000 => format!("{:.1} MiB", size / KIB.powi(2)),
        _ => format!("{:.2} GiB", size / KIB.powi(3)),
    }
}

/// What `thread` is waiting on, in words.
pub fn asks(thread: &Thread) -> String {
    let mut parts = Vec::new();
    if !thread.approvals.is_empty() {
        parts.push(plural(thread.approvals.len(), "approval", "approvals"));
    }
    if !thread.prompts.is_empty() {
        parts.push(plural(thread.prompts.len(), "question", "questions"));
    }
    if !thread.folder_requests.is_empty() {
        parts.push(plural(
            thread.folder_requests.len(),
            "folder request",
            "folder requests",
        ));
    }
    let changes = crate::waiting::open_requests(thread).count();
    if changes > 0 {
        parts.push(plural(changes, "change request", "change requests"));
    }
    listed(&parts)
}

/// `parts` as one phrase: "a", "a and b", "a, b and c".
pub fn listed<S: std::borrow::Borrow<str>>(parts: &[S]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.borrow().to_owned(),
        [first @ .., last] => format!("{} and {}", first.join(", "), last.borrow()),
    }
}

/// How long before `now` something at `at` happened, both in Unix seconds.
pub fn ago(now: u64, at: u64) -> String {
    match now.saturating_sub(at) {
        0..60 => "Just now".to_owned(),
        seconds => format!("{} ago", duration(seconds)),
    }
}

/// A journal event in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventWords {
    pub text: String,
    /// The page that shows what changed, and the conversation, agent or
    /// project it opens on.
    pub place: Option<(Place, Option<String>)>,
}
impl EventWords {
    fn at(place: Place, text: String) -> Self {
        Self {
            text,
            place: Some((place, None)),
        }
    }
    fn on(place: Place, id: impl ToString, text: String) -> Self {
        Self {
            text,
            place: Some((place, Some(id.to_string()))),
        }
    }
    fn nowhere(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            place: None,
        }
    }
}

/// `kind` in words, with the place that shows what changed. The journal keeps
/// IDs only, so a thing that is gone by now is called removed.
pub fn event_words(kind: &EventKind, snapshot: &Snapshot) -> EventWords {
    let conversation = |id: &Id, text: &dyn Fn(&str) -> String| match snapshot.thread(*id) {
        Some(thread) => EventWords::on(
            Place::Conversation,
            id,
            text(&format!("“{}”", thread.title)),
        ),
        None => EventWords::nowhere(text("a conversation that no longer exists")),
    };
    match kind {
        EventKind::ThreadChanged { id } => {
            conversation(id, &|c| format!("Conversation {c} changed"))
        }
        EventKind::ThreadCreated { id } => {
            conversation(id, &|c| format!("Conversation {c} started"))
        }
        // The journal keeps no earlier title, so only the current one is named.
        EventKind::ThreadRenamed { id } => {
            conversation(id, &|c| format!("Conversation renamed; now called {c}"))
        }
        EventKind::ThreadDeleted { .. } => EventWords::nowhere("Conversation deleted"),
        EventKind::RunEnded { thread, state } => {
            let ended = match state {
                RunState::Failed => "failed",
                RunState::Cancelled => "was stopped",
                RunState::Complete => "finished",
                // Not sent by the gateway; said without claiming success.
                RunState::Idle | RunState::Running | RunState::Cancelling => "ended",
            };
            conversation(thread, &|c| format!("Reply {ended} in {c}"))
        }
        EventKind::BackendActivity { thread, title } => {
            conversation(thread, &|c| format!("{title} (in {c})"))
        }
        EventKind::ApprovalRequested { thread, .. } => conversation(thread, &|c| {
            format!("A tool call is waiting for approval in {c}")
        }),
        EventKind::ApprovalResolved {
            thread, outcome, ..
        } => {
            let outcome = match outcome {
                ApprovalOutcome::Approved => "approved",
                ApprovalOutcome::Denied => "denied",
                ApprovalOutcome::Expired => "expired unanswered",
                ApprovalOutcome::Revoked => "withdrawn when its permission changed",
            };
            conversation(thread, &|c| format!("Tool call {outcome} in {c}"))
        }
        EventKind::PromptRequested { thread, .. } => {
            conversation(thread, &|c| format!("The agent asked a question in {c}"))
        }
        EventKind::PromptResolved {
            thread, outcome, ..
        } => {
            let outcome = match outcome {
                PromptOutcome::Answered => "answered",
                PromptOutcome::Declined => "declined",
                PromptOutcome::Expired => "expired unanswered",
            };
            conversation(thread, &|c| format!("Question {outcome} in {c}"))
        }
        EventKind::AppRequested { thread, .. } => {
            conversation(thread, &|c| format!("The agent asked for a change in {c}"))
        }
        EventKind::AppRequestSettled { thread, state, .. } => conversation(thread, &|c| {
            format!("Change request {} in {c}", state.name())
        }),
        EventKind::CatalogChanged { provider } => {
            let name = snapshot
                .settings
                .providers
                .iter()
                .find(|entry| entry.id == *provider)
                .map_or("a removed connection", |entry| entry.label.as_str());
            EventWords::at(Place::Connections, format!("Model list updated for {name}"))
        }
        EventKind::DownloadChanged(download) => {
            let what = match download.state {
                DownloadState::Queued => "queued",
                DownloadState::Running => "in progress",
                DownloadState::Paused => "paused",
                DownloadState::Complete => "finished",
                DownloadState::Failed => "failed",
                DownloadState::Cancelled => "cancelled",
            };
            EventWords::at(
                Place::Downloads,
                format!("Download {what}: {}", download.name),
            )
        }
        EventKind::SettingsChanged => EventWords::at(Place::Gateway, "Settings saved".to_owned()),
        EventKind::ProjectChanged { id } => {
            let name = snapshot
                .projects
                .iter()
                .find(|project| project.id == *id)
                .map_or("A removed project", |project| project.name.as_str());
            EventWords::at(Place::Projects, format!("Project {name} changed"))
        }
        EventKind::GoalChanged { project, goal } => {
            let title = snapshot
                .goals
                .iter()
                .find(|entry| entry.id == *goal)
                .map_or("A removed goal", |entry| entry.title.as_str());
            EventWords::on(Place::Work, project, format!("Goal {title} changed"))
        }
        EventKind::WorkItemChanged { project, item } => {
            let title = snapshot
                .work_items
                .iter()
                .find(|entry| entry.id == *item)
                .map_or("A removed work item", |entry| entry.title.as_str());
            EventWords::on(Place::Work, project, format!("Work item {title} changed"))
        }
        EventKind::MessengerChanged { name } => {
            EventWords::at(Place::Messengers, format!("Messenger {name} changed"))
        }
        EventKind::McpServerChanged { name } => {
            EventWords::at(Place::Extensions, format!("MCP server {name} changed"))
        }
        EventKind::ExtensionChanged { id } => {
            let name = snapshot
                .plugin(id)
                .map_or(id.as_str(), |plugin| plugin.name.as_str());
            EventWords::at(Place::Extensions, format!("Extension {name} changed"))
        }
        EventKind::JoshuaChanged { id } => {
            let name = snapshot
                .joshua_instance(*id)
                .map_or("a Joshua engine", |inst| inst.config.name.as_str());
            EventWords::at(Place::Joshua, format!("Joshua engine {name} updated"))
        }
        EventKind::JoshuaRemoved { .. } => {
            EventWords::at(Place::Joshua, "Joshua engine removed".to_owned())
        }
        EventKind::JobChanged { id } => match snapshot.jobs.iter().find(|job| job.id == *id) {
            Some(job) => conversation(&job.thread, &|c| {
                format!("Scheduled message {} changed in {c}", job.name)
            }),
            None => EventWords::nowhere("A removed scheduled message changed"),
        },
        EventKind::GraphChanged { owner, name } => match owner {
            GraphOwner::Agent { agent } => EventWords::on(
                Place::Agent,
                agent,
                format!("Decision graph {name} of agent {agent} changed"),
            ),
            GraphOwner::Project { project } => {
                let project = snapshot
                    .projects
                    .iter()
                    .find(|p| p.id == *project)
                    .map_or("a removed project", |p| p.name.as_str());
                EventWords::at(
                    Place::Graphs,
                    format!("Decision graph {name} of {project} changed"),
                )
            }
            GraphOwner::Gateway => {
                EventWords::at(Place::Graphs, format!("Decision graph {name} changed"))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Mode,
        app::{AppRequest, AppRequestState, ChangeRequest},
    };
    use std::collections::BTreeSet;
    use uuid::Uuid;

    #[test]
    fn prices_and_balances_say_what_was_reported() {
        assert_eq!(per_million(0.000_003), "3.00");
        assert_eq!(per_million(0.000_000_075), "0.075");
        assert_eq!(per_million(0.0), "0.00");
        let mut catalog = Catalog {
            provider: Uuid::new_v4(),
            source: String::new(),
            fetched_at: 0,
            expires_at: 0,
            models: vec![],
            balance: None,
            balance_currency: None,
            token_balance: None,
        };
        assert_eq!(balance(&catalog), None);
        catalog.token_balance = Some(12);
        assert_eq!(balance(&catalog).unwrap(), "12 tokens");
        catalog.balance = Some(4.5);
        assert_eq!(balance(&catalog).unwrap(), "4.50 units");
        catalog.balance_currency = Some("USD".into());
        assert_eq!(balance(&catalog).unwrap(), "4.50 USD");
    }

    #[test]
    fn durations_use_their_largest_whole_unit() {
        assert_eq!(duration(5), "under a minute");
        assert_eq!(duration(60), "1 minute");
        assert_eq!(duration(7_199), "1 hour");
        assert_eq!(duration(2 * 86_400), "2 days");
    }

    #[test]
    fn sizes_use_their_largest_unit() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1024), "1 KiB");
        assert_eq!(bytes(3 << 19), "1.5 MiB");
        assert_eq!(bytes(5 << 29), "2.50 GiB");
    }

    #[test]
    fn a_waiting_ticket_says_on_what() {
        assert_eq!(waiting_text(&WaitingOn::User), "Waiting on you");
        let two: BTreeSet<_> = [Uuid::new_v4(), Uuid::new_v4()].into();
        assert_eq!(
            waiting_text(&WaitingOn::Tickets(two)),
            "Waiting on 2 tickets"
        );
        assert_eq!(
            waiting_text(&WaitingOn::Outside("the vendor".into())),
            "Waiting: the vendor"
        );
    }

    #[test]
    fn a_handoff_says_how_from_whom_and_when() {
        let rae = Party::Agent("rae".into());
        let last = |from: Option<Party>, how| LastHeld {
            from,
            to: Party::User,
            how,
            at: 1_000,
        };
        assert_eq!(
            last_handoff(&last(Some(rae.clone()), Arrival::AskedUser), 1_900, None),
            "rae asked you 15 minutes ago"
        );
        assert_eq!(
            last_handoff(&last(Some(Party::User), Arrival::HandedOff), 8_200, None),
            "Handed off from you 2 hours ago"
        );
        assert_eq!(
            last_handoff(&last(None, Arrival::Opened), 1_010, None),
            "Opened under a minute ago"
        );
    }

    #[test]
    fn closed_tickets_only_reopen_and_nothing_moves_to_active() {
        for status in [TicketStatus::Done, TicketStatus::Cancelled] {
            assert_eq!(ticket_moves(status).len(), 1);
            assert_eq!(ticket_moves(status)[0].0, StatusChange::Reopen);
        }
        for status in TicketStatus::ALL {
            assert!(
                ticket_moves(status)
                    .iter()
                    .all(|(to, _)| !matches!(to, StatusChange::Reopen) || !status.is_open())
            );
        }
        assert!(
            ticket_moves(TicketStatus::Active)
                .iter()
                .all(|(to, _)| *to != StatusChange::Backlog),
            "work under way does not go back to the backlog"
        );
    }

    #[test]
    fn only_a_task_waits_for_its_criteria() {
        assert!(blocks_done(TicketKind::Task, 1));
        assert!(!blocks_done(TicketKind::Task, 0));
        assert!(!blocks_done(TicketKind::Goal, 2));
    }

    #[test]
    fn a_step_says_how_it_arrived_and_for_how_long() {
        let step = TrailStep {
            holder: Party::Agent("rae".into()),
            since: 100,
            how: Arrival::HandedOff,
            note: Some("needs signing".into()),
            held_for: Some(7_200),
            conversation: None,
        };
        assert_eq!(
            step_hint(&step, 0),
            "Handed off, held 2 hours: needs signing"
        );
        let current = TrailStep {
            held_for: None,
            note: None,
            ..step
        };
        assert_eq!(
            step_hint(&current, 100 + 120),
            "Handed off, holding it for 2 minutes"
        );
    }

    #[test]
    fn ages_round_down_to_the_largest_whole_unit() {
        assert_eq!(ago(100, 100), "Just now");
        assert_eq!(ago(100, 200), "Just now");
        assert_eq!(ago(3_659, 0), "1 hour ago");
        assert_eq!(ago(179, 0), "2 minutes ago");
        assert_eq!(ago(86_400 * 3, 0), "3 days ago");
    }

    /// A request to change the app counts too: a conversation waiting on one
    /// alone would otherwise say it waits on nothing.
    #[test]
    fn a_conversation_waits_on_its_open_change_requests() {
        let mut thread = Thread::new(Uuid::new_v4().to_string(), Mode::Chat);
        assert_eq!(asks(&thread), "");
        let request = |state| AppRequest {
            id: Uuid::new_v4(),
            call: Uuid::new_v4().to_string(),
            at: 0,
            request: ChangeRequest {
                place: Place::Appearance.name().to_owned(),
                id: None,
                why: Uuid::new_v4().to_string(),
                changes: vec![],
                details: None,
            },
            state,
        };
        thread.app_requests = vec![
            request(AppRequestState::Open),
            request(AppRequestState::Done),
        ];
        assert_eq!(asks(&thread), "1 change request");
    }

    #[test]
    fn a_blocked_agent_says_why_before_the_ticket_does() {
        let user = Some(&WaitingOn::User);
        assert_eq!(
            held_up(user, Some(AgentBlock::Disabled)),
            "The agent is disabled"
        );
        assert_eq!(
            held_up(None, Some(AgentBlock::NotStaffed)),
            "The agent is not staffed on its project"
        );
        assert_eq!(held_up(user, None), "Waiting on you");
    }
}
