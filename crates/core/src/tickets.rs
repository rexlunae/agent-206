//! Tickets: work orders that assign an agent, or the user, to a piece of a
//! project's work and track that assignment until it is done
//! (docs/spec/tickets.md).
//!
//! A ticket carries no authority (TKT-003): it names no capabilities, models,
//! tool permissions or budgets. Whoever holds it works under their own
//! staffing. Tickets live in the gateway's database, not in the snapshot, so
//! clients read them in pages (TKT-092).
use crate::Id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Longest title, in bytes.
pub const MAX_TITLE: usize = 160;
/// Longest brief, in bytes.
pub const MAX_BRIEF: usize = 16 * 1024;
/// Most acceptance criteria on one ticket.
pub const MAX_CRITERIA: usize = 64;
/// Longest acceptance criterion, in bytes.
pub const MAX_CRITERION: usize = 1024;
/// Longest evidence for one checked criterion, in bytes.
pub const MAX_EVIDENCE: usize = 4 * 1024;
/// Most links on one ticket.
pub const MAX_LINKS: usize = 32;
/// Longest link target, in bytes.
pub const MAX_LINK: usize = 2048;
/// Most tickets one ticket depends on or waits for.
pub const MAX_DEPENDS_ON: usize = 32;
/// Longest comment, in bytes.
pub const MAX_COMMENT: usize = 8 * 1024;
/// Longest reason for waiting on something outside or for cancelling.
pub const MAX_REASON: usize = 2 * 1024;
/// Deepest parent chain: a ticket and at most this many ancestors (TKT-004).
pub const MAX_DEPTH: usize = 8;
/// Most open tickets in one project (TKT-092).
pub const MAX_OPEN_PER_PROJECT: usize = 4096;
/// Most tickets or history entries in one page.
pub const MAX_PAGE: u32 = 200;
/// Closed tickets an agent's queue shows.
pub const RECENTLY_CLOSED: usize = 20;
/// Longest agent id a ticket names, the same as an agent file's.
pub const MAX_AGENT_ID: usize = 64;

/// What a ticket is for (TKT-014).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketKind {
    /// Work a run carries out.
    Task,
    /// An outcome its child tickets carry; never worked by a run itself.
    Goal,
}
impl TicketKind {
    pub const ALL: [Self; 2] = [Self::Task, Self::Goal];

    pub fn label(self) -> &'static str {
        match self {
            Self::Task => "Task",
            Self::Goal => "Goal",
        }
    }
}

/// Where a ticket is in its life (TKT-010).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketStatus {
    /// Not yet to be worked.
    Backlog,
    /// To be taken by its assignee.
    Ready,
    /// A run may be working it. Only the gateway sets it (TKT-012).
    Active,
    /// Held up; the ticket says by what.
    Waiting,
    /// Sent to a reviewer.
    Review,
    Done,
    Cancelled,
}
impl TicketStatus {
    pub const ALL: [Self; 7] = [
        Self::Backlog,
        Self::Ready,
        Self::Active,
        Self::Waiting,
        Self::Review,
        Self::Done,
        Self::Cancelled,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Backlog => "Backlog",
            Self::Ready => "Ready",
            Self::Active => "Active",
            Self::Waiting => "Waiting",
            Self::Review => "In review",
            Self::Done => "Done",
            Self::Cancelled => "Cancelled",
        }
    }

    /// The name it has on the wire and in tool arguments.
    pub fn name(self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::Ready => "ready",
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Review => "review",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }

    /// Done and Cancelled close a ticket; every other status leaves it open.
    pub fn is_open(self) -> bool {
        !matches!(self, Self::Done | Self::Cancelled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketPriority {
    Low,
    Normal,
    High,
    Urgent,
}
impl TicketPriority {
    pub const ALL: [Self; 4] = [Self::Low, Self::Normal, Self::High, Self::Urgent];

    /// The name it has on the wire and in tool arguments.
    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
            Self::Urgent => "urgent",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Normal => "Normal",
            Self::High => "High",
            Self::Urgent => "Urgent",
        }
    }
}

/// Who owns a ticket or must act on it now.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Party {
    User,
    /// An agent, by its id.
    Agent(String),
}
impl Party {
    pub fn agent(&self) -> Option<&str> {
        match self {
            Self::User => None,
            Self::Agent(id) => Some(id),
        }
    }
}
impl std::fmt::Display for Party {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User => f.write_str("the user"),
            Self::Agent(id) => f.write_str(id),
        }
    }
}

/// Who opened a ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Requester {
    User,
    Agent(String),
    /// A trigger, by its id.
    Trigger(Id),
}

/// Who made a change recorded in a ticket's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    User,
    Agent(String),
    /// The gateway itself, for example returning a ticket to Ready when the
    /// tickets it waited on closed (TKT-011).
    Gateway,
}

/// What a Waiting ticket waits for (TKT-011).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingOn {
    /// The user; the user is the assignee meanwhile.
    User,
    /// These tickets of the same project; the ticket returns to Ready by
    /// itself when they have all closed.
    Tickets(BTreeSet<Id>),
    /// Something outside the gateway, described.
    Outside(String),
}

/// One acceptance criterion and, once checked, its evidence (TKT-040).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    /// Unique within its ticket, never reused.
    pub id: u32,
    pub text: String,
    pub check: Option<CriterionCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionCheck {
    /// What was run or seen, and its result.
    pub evidence: String,
    pub by: Actor,
    pub at: u64,
}

/// A typed link from a ticket (TKT-001, TKT-100). The gateway never follows
/// one: a linked work item is read and changed only through the development
/// process's own tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    /// A literate-ai queue item by its ID, for example `API-012`, or an issue
    /// in an external tracker by URL.
    WorkItem(String),
    PullRequest(String),
    Commit(String),
    Url(String),
}
impl Link {
    pub fn target(&self) -> &str {
        match self {
            Self::WorkItem(target)
            | Self::PullRequest(target)
            | Self::Commit(target)
            | Self::Url(target) => target,
        }
    }
}

/// The latest handoff of a ticket: its newest `Held` history entry, with the
/// holder before it (TKT-094).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastHeld {
    /// Absent when the ticket was opened to its first holder.
    pub from: Option<Party>,
    pub to: Party,
    pub how: Arrival,
    pub at: u64,
}

/// A ticket (TKT-001).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub id: Id,
    /// `<PROJECT>-<n>`, unique in its project and never reused.
    pub key: String,
    pub project: Id,
    pub kind: TicketKind,
    pub title: String,
    /// What is wanted and why, Markdown.
    pub brief: String,
    pub acceptance: Vec<Criterion>,
    pub status: TicketStatus,
    /// Set exactly when `status` is Waiting.
    pub waiting: Option<WaitingOn>,
    pub priority: TicketPriority,
    pub owner: Party,
    pub assignee: Party,
    pub requester: Requester,
    pub parent: Option<Id>,
    pub depends_on: BTreeSet<Id>,
    pub links: Vec<Link>,
    /// Each agent that has held the ticket, and its conversation for it
    /// (TKT-020).
    pub conversations: BTreeMap<String, Id>,
    /// Its latest handoff; absent only on tickets written before it was
    /// recorded.
    #[serde(default)]
    pub last_held: Option<LastHeld>,
    pub opened_at: u64,
    /// When the ticket took its current status; for a Ready ticket, when it
    /// became ready (AGT-040).
    pub status_since: u64,
    /// Incremented on every change; changes name the revision they read.
    pub revision: u64,
    /// The id the next criterion takes.
    pub next_criterion: u32,
}

/// A new ticket the user opens. It starts Ready, Waiting on the tickets it
/// depends on while any is open, or in the Backlog when asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketDraft {
    pub project: Id,
    pub kind: TicketKind,
    pub title: String,
    pub brief: String,
    pub acceptance: Vec<String>,
    pub priority: TicketPriority,
    /// The owner, who is also the first assignee. An agent must be staffed
    /// on the project.
    pub owner: Party,
    pub parent: Option<Id>,
    pub depends_on: BTreeSet<Id>,
    pub links: Vec<Link>,
    pub backlog: bool,
}

/// The editable content of a ticket, sent whole; the history names the
/// fields that changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketEdit {
    pub title: String,
    pub brief: String,
    pub priority: TicketPriority,
    pub parent: Option<Id>,
    pub depends_on: BTreeSet<Id>,
    pub links: Vec<Link>,
}

/// A status the user moves a ticket to. Active is not among them: only the
/// gateway starts work (TKT-012).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusChange {
    Backlog,
    Ready,
    Wait(WaitingOn),
    /// Refused for a task while a criterion is unchecked (TKT-041).
    Done,
    Cancel {
        reason: String,
    },
    /// A closed ticket back to Ready.
    Reopen,
}

/// One change the user makes to a ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketChange {
    Edit(TicketEdit),
    /// Make `to` the owner and the assignee (TKT-096).
    Assign {
        to: Party,
    },
    Status(StatusChange),
    Comment(String),
    AddCriterion(String),
    /// Removal is kept in the history (TKT-042).
    RemoveCriterion(u32),
    Check {
        criterion: u32,
        evidence: String,
    },
    /// Make the agent `to` the owner and the assignee with `note`, as the
    /// owning agent passes on its work (TKT-050); a ticket being worked
    /// returns to Ready for its new owner. Past [`MAX_HANDOFFS`] handoffs
    /// and returns without the user, the ticket goes to the user instead
    /// (TKT-053).
    HandOff {
        to: Party,
        note: String,
    },
    /// Send the ticket for review: to the owner's first reviewer staffed
    /// on the project, else its requester, else the user (TKT-051).
    Submit,
    /// The reviewer's verdict on a ticket in Review (TKT-052).
    Review(Verdict),
}

/// What a reviewer decides (TKT-052).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Done, when every criterion has its evidence (TKT-041).
    Approve,
    /// Back to the owner with this comment.
    RequestChanges(String),
}

/// Handoffs and returns a ticket takes without the user's involvement
/// before the next goes to the user instead (TKT-053).
pub const MAX_HANDOFFS: usize = 16;
/// Open tickets one agent may have opened, in all projects (TKT-061).
pub const MAX_OPENED_BY_AGENT: usize = 64;
/// Tickets one agent's run may open (TKT-061).
pub const MAX_OPENED_PER_RUN: u32 = 32;

/// How a holder came to hold a ticket, for its trail (TKT-093).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arrival {
    Opened,
    Assigned,
    HandedOff,
    SentForReview,
    Returned,
    AskedUser,
    /// Back to the owner when waiting on the user ended.
    Resumed,
}
impl Arrival {
    pub fn label(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Assigned => "assigned",
            Self::HandedOff => "handed off",
            Self::SentForReview => "sent for review",
            Self::Returned => "returned",
            Self::AskedUser => "asked the user",
            Self::Resumed => "resumed",
        }
    }
}

/// A field whose change the history records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketField {
    Title,
    Brief,
    Priority,
    Parent,
    DependsOn,
    Links,
}

/// What one history entry records (TKT-013).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketEvent {
    Opened,
    Edited {
        fields: Vec<TicketField>,
    },
    Status {
        from: TicketStatus,
        to: TicketStatus,
        waiting: Option<WaitingOn>,
        /// Why it was cancelled.
        reason: Option<String>,
    },
    /// A new assignee: one step of the trail.
    Held {
        to: Party,
        how: Arrival,
        note: Option<String>,
    },
    Owner {
        from: Party,
        to: Party,
    },
    Comment(String),
    CriterionAdded {
        id: u32,
        text: String,
    },
    CriterionRemoved {
        id: u32,
        text: String,
    },
    Checked {
        id: u32,
        evidence: String,
    },
}

/// One entry of a ticket's history. Entries are never edited or deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketEntry {
    /// From 1, in order, per ticket.
    pub seq: u64,
    pub at: u64,
    pub by: Actor,
    pub event: TicketEvent,
}

impl TicketEntry {
    /// The entry as a line of news or of a brief: who did what.
    pub fn describe(&self) -> String {
        let by = match &self.by {
            Actor::User => "the user".to_owned(),
            Actor::Agent(agent) => agent.clone(),
            Actor::Gateway => "the gateway".to_owned(),
        };
        let what = match &self.event {
            TicketEvent::Opened => "opened the ticket".to_owned(),
            TicketEvent::Edited { fields } => format!("edited {fields:?}").to_lowercase(),
            TicketEvent::Status {
                to,
                reason,
                waiting,
                ..
            } => {
                let mut text = format!("moved it to {}", to.label());
                match waiting {
                    Some(WaitingOn::User) => text.push_str(", waiting on the user"),
                    Some(WaitingOn::Tickets(ids)) => {
                        text.push_str(&format!(", waiting on {} tickets", ids.len()));
                    }
                    Some(WaitingOn::Outside(what)) => {
                        text.push_str(&format!(", waiting on: {what}"));
                    }
                    None => {}
                }
                if let Some(reason) = reason {
                    text.push_str(&format!(" ({reason})"));
                }
                text
            }
            TicketEvent::Held { to, how, note } => {
                let mut text = format!("{} it to {to}", how.label());
                if let Some(note) = note {
                    text.push_str(&format!(": {note}"));
                }
                text
            }
            TicketEvent::Owner { to, .. } => format!("made {to} its owner"),
            TicketEvent::Comment(text) => format!("commented: {text}"),
            TicketEvent::CriterionAdded { id, text } => format!("added criterion {id}: {text}"),
            TicketEvent::CriterionRemoved { id, text } => format!("removed criterion {id}: {text}"),
            TicketEvent::Checked { id, evidence } => {
                format!("checked criterion {id} with evidence: {evidence}")
            }
        };
        format!("{by} {what}")
    }
}

/// Which tickets of a project to list. Empty sets match everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketQuery {
    pub project: Id,
    /// Empty: open tickets only.
    pub statuses: BTreeSet<TicketStatus>,
    pub assignee: Option<Party>,
    pub owner: Option<Party>,
    pub parent: Option<Id>,
    /// Matched, ignoring case, against the key, title and brief.
    pub text: Option<String>,
    /// Only tickets numbered below this, for the next page.
    pub before: Option<u64>,
    /// At most [`MAX_PAGE`].
    pub limit: u32,
}

/// A ticket as lists show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketSummary {
    pub id: Id,
    pub key: String,
    pub project: Id,
    pub number: u64,
    pub kind: TicketKind,
    pub title: String,
    pub status: TicketStatus,
    pub priority: TicketPriority,
    pub owner: Party,
    pub assignee: Party,
    pub parent: Option<Id>,
    pub depends_on: BTreeSet<Id>,
    pub waiting: Option<WaitingOn>,
    pub status_since: u64,
    pub revision: u64,
    /// Every ticket opened before this was recorded was the user's.
    #[serde(default = "user_requested")]
    pub requester: Requester,
    #[serde(default)]
    pub last_held: Option<LastHeld>,
}
fn user_requested() -> Requester {
    Requester::User
}
impl TicketSummary {
    /// Whether the user has to act on it: they hold it, and it is neither
    /// parked nor waiting for something else. A goal is carried by its child
    /// tickets until it is to be reviewed or answered.
    pub fn is_for_user(&self) -> bool {
        self.assignee == Party::User
            && match self.status {
                TicketStatus::Ready | TicketStatus::Active => self.kind == TicketKind::Task,
                TicketStatus::Review => true,
                TicketStatus::Waiting => self.waiting == Some(WaitingOn::User),
                TicketStatus::Backlog | TicketStatus::Done | TicketStatus::Cancelled => false,
            }
    }

    pub fn of(ticket: &Ticket, number: u64) -> Self {
        Self {
            id: ticket.id,
            key: ticket.key.clone(),
            project: ticket.project,
            number,
            kind: ticket.kind,
            title: ticket.title.clone(),
            status: ticket.status,
            priority: ticket.priority,
            owner: ticket.owner.clone(),
            assignee: ticket.assignee.clone(),
            parent: ticket.parent,
            depends_on: ticket.depends_on.clone(),
            waiting: ticket.waiting.clone(),
            status_since: ticket.status_since,
            revision: ticket.revision,
            requester: ticket.requester.clone(),
            last_held: ticket.last_held.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketPage {
    /// Newest first.
    pub tickets: Vec<TicketSummary>,
    /// Pass as `before` for the next page; absent on the last.
    pub next: Option<u64>,
}

/// One ticket with what its page shows beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketView {
    pub ticket: Ticket,
    /// Its children by status; a goal's progress (TKT-014).
    pub children: BTreeMap<TicketStatus, u32>,
    /// The latest history entries, newest first; older ones are read with
    /// `TicketHistory`.
    pub recent: Vec<TicketEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TicketHistory {
    /// Newest first.
    pub entries: Vec<TicketEntry>,
    /// Pass as `before` for the next page; absent on the last.
    pub next: Option<u64>,
    /// What watchers posted about these entries, and how each post went
    /// (TKT-081), by entry.
    #[serde(default)]
    pub posts: Vec<crate::watchers::WatcherPost>,
}

/// One holder on a ticket's trail (TKT-093).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailStep {
    pub holder: Party,
    pub since: u64,
    pub how: Arrival,
    pub note: Option<String>,
    /// Seconds held; absent for the current holder.
    pub held_for: Option<u64>,
    /// The holder's conversation for the ticket, if it has one.
    pub conversation: Option<Id>,
}

/// Everyone who has held a ticket, in order (TKT-093).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketTrail {
    pub ticket: Id,
    pub key: String,
    pub steps: Vec<TrailStep>,
}
impl TicketTrail {
    /// The trail from a ticket's whole history, oldest entry first.
    pub fn from_history(ticket: &Ticket, history: &[TicketEntry]) -> Self {
        let mut steps: Vec<TrailStep> = Vec::new();
        for entry in history {
            if let TicketEvent::Held { to, how, note } = &entry.event {
                if let Some(last) = steps.last_mut() {
                    last.held_for = Some(entry.at.saturating_sub(last.since));
                }
                steps.push(TrailStep {
                    holder: to.clone(),
                    since: entry.at,
                    how: *how,
                    note: note.clone(),
                    held_for: None,
                    conversation: to
                        .agent()
                        .and_then(|agent| ticket.conversations.get(agent))
                        .copied(),
                });
            }
        }
        Self {
            ticket: ticket.id,
            key: ticket.key.clone(),
            steps,
        }
    }
}

/// An agent's tickets as its queue page shows them (TKT-095).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentQueue {
    pub agent: String,
    pub max_active: u8,
    /// How many tickets it holds Active.
    pub active_count: u32,
    pub active: Vec<TicketSummary>,
    /// In the order the agent takes them: priority, then when each became
    /// ready (AGT-040).
    pub ready: Vec<TicketSummary>,
    /// Waiting tickets it owns, and Ready or Active tickets it cannot work
    /// because it is disabled or no longer staffed on their project
    /// (AGT-007, AGT-033).
    pub waiting: Vec<WaitingTicket>,
    /// Its own tickets in review.
    pub in_review: Vec<TicketSummary>,
    /// Tickets it is reviewing.
    pub reviewing: Vec<TicketSummary>,
    pub recently_closed: Vec<TicketSummary>,
}
impl AgentQueue {
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
            && self.ready.is_empty()
            && self.waiting.is_empty()
            && self.in_review.is_empty()
            && self.reviewing.is_empty()
            && self.recently_closed.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingTicket {
    pub ticket: TicketSummary,
    pub on: Option<WaitingOn>,
    /// Why the agent cannot work it, whatever its status says.
    pub blocked: Option<AgentBlock>,
}

/// Why an agent cannot work the tickets it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentBlock {
    /// The agent is disabled (AGT-007).
    Disabled,
    /// The agent is not staffed on the ticket's project (AGT-033).
    NotStaffed,
}

/// The `<PROJECT>` part of a key: the project name's ASCII letters and
/// digits, upper-cased, at most eight; `T` when it has none.
pub fn key_prefix(project_name: &str) -> String {
    let prefix: String = project_name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if prefix.is_empty() {
        "T".to_owned()
    } else {
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_take_the_project_names_letters_and_digits() {
        assert_eq!(key_prefix("agent-206 main"), "AGENT206");
        assert_eq!(key_prefix("Books"), "BOOKS");
        assert_eq!(key_prefix("—"), "T");
    }

    #[test]
    fn the_trail_lists_each_holder_with_how_long_it_held_the_ticket() {
        let mut conversations = BTreeMap::new();
        let thread = Id::new_v4();
        conversations.insert("writer".to_owned(), thread);
        let ticket = Ticket {
            id: Id::new_v4(),
            key: "B-1".into(),
            project: Id::new_v4(),
            kind: TicketKind::Task,
            title: "t".into(),
            brief: String::new(),
            acceptance: vec![],
            status: TicketStatus::Ready,
            waiting: None,
            priority: TicketPriority::Normal,
            owner: Party::User,
            assignee: Party::User,
            requester: Requester::User,
            parent: None,
            depends_on: BTreeSet::new(),
            links: vec![],
            conversations,
            last_held: None,
            opened_at: 10,
            status_since: 10,
            revision: 3,
            next_criterion: 1,
        };
        let held = |seq, at, to: Party, how| TicketEntry {
            seq,
            at,
            by: Actor::User,
            event: TicketEvent::Held {
                to,
                how,
                note: None,
            },
        };
        let history = [
            held(1, 10, Party::Agent("writer".into()), Arrival::Opened),
            TicketEntry {
                seq: 2,
                at: 20,
                by: Actor::User,
                event: TicketEvent::Comment("hi".into()),
            },
            held(3, 70, Party::User, Arrival::Assigned),
        ];
        let trail = TicketTrail::from_history(&ticket, &history);
        assert_eq!(trail.steps.len(), 2);
        assert_eq!(trail.steps[0].held_for, Some(60));
        assert_eq!(trail.steps[0].conversation, Some(thread));
        assert_eq!(trail.steps[1].held_for, None);
        assert_eq!(trail.steps[1].holder, Party::User);
    }
}
