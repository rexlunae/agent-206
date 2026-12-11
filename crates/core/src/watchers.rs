//! Ticket watchers (TKT-080 – TKT-082): messenger destinations the user
//! adds to hear when a ticket, an agent's tickets or a project's tickets
//! close, wait on the user, fail or ask for review. Only the user adds or
//! removes them; agents have no tool for it.
use crate::{
    Id,
    schedule::Delivery,
    tickets::{Party, Ticket},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Most watchers one gateway keeps.
pub const MAX_WATCHERS: usize = 256;
/// Most bytes of a ticket comment a post quotes.
pub const MAX_QUOTE: usize = 1024;

/// Which tickets a watcher hears about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchScope {
    /// One ticket.
    Ticket(Id),
    /// Every ticket the agent owns or is assigned, in any project.
    Agent(String),
    /// Every ticket of the project.
    Project(Id),
}
impl WatchScope {
    pub fn covers(&self, ticket: &Ticket) -> bool {
        match self {
            Self::Ticket(id) => ticket.id == *id,
            Self::Agent(agent) => [&ticket.owner, &ticket.assignee]
                .into_iter()
                .any(|party| matches!(party, Party::Agent(a) if a == agent)),
            Self::Project(id) => ticket.project == *id,
        }
    }
}

/// What a watcher posts about (TKT-080).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchEvent {
    /// Done or cancelled.
    Closed,
    /// Waiting on the user, for any reason.
    WaitingOnUser,
    /// A run working it failed and the gateway sent it to the user.
    Failed,
    /// Sent for review.
    ReviewRequested,
}
impl WatchEvent {
    pub const ALL: [Self; 4] = [
        Self::Closed,
        Self::WaitingOnUser,
        Self::Failed,
        Self::ReviewRequested,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::WaitingOnUser => "waiting on you",
            Self::Failed => "failed",
            Self::ReviewRequested => "review requested",
        }
    }
}

/// A watcher as the user describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatcherDraft {
    pub scope: WatchScope,
    /// A webhook, or an allowed chat of a messenger that can post, by its
    /// name or `name/chat`, as `send_message` takes it.
    pub destination: String,
    /// At least one.
    pub events: BTreeSet<WatchEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watcher {
    pub id: Id,
    pub scope: WatchScope,
    pub destination: String,
    pub events: BTreeSet<WatchEvent>,
    /// Unix seconds.
    pub created: u64,
}

/// One watcher's post about one history entry, and how its delivery went
/// (TKT-081). Kept after the watcher is removed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatcherPost {
    /// The history entry it reports.
    pub seq: u64,
    pub watcher: Id,
    pub destination: String,
    /// Which of the watcher's events the entry was.
    pub events: BTreeSet<WatchEvent>,
    pub delivery: Delivery,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tickets::{TicketKind, TicketPriority, TicketStatus};

    #[test]
    fn a_scope_covers_its_ticket_its_agents_tickets_or_its_project() {
        let ticket = Ticket {
            id: Id::new_v4(),
            key: "P-1".into(),
            project: Id::new_v4(),
            kind: TicketKind::Task,
            title: "t".into(),
            brief: String::new(),
            acceptance: vec![],
            status: TicketStatus::Ready,
            waiting: None,
            priority: TicketPriority::Normal,
            owner: Party::Agent("lee".into()),
            assignee: Party::Agent("rae".into()),
            requester: crate::tickets::Requester::User,
            parent: None,
            depends_on: Default::default(),
            links: vec![],
            conversations: Default::default(),
            last_held: None,
            opened_at: 1,
            status_since: 1,
            revision: 1,
            next_criterion: 1,
        };
        assert!(WatchScope::Ticket(ticket.id).covers(&ticket));
        assert!(!WatchScope::Ticket(Id::new_v4()).covers(&ticket));
        assert!(WatchScope::Agent("rae".into()).covers(&ticket));
        assert!(WatchScope::Agent("lee".into()).covers(&ticket));
        assert!(!WatchScope::Agent("kim".into()).covers(&ticket));
        assert!(WatchScope::Project(ticket.project).covers(&ticket));
        assert!(!WatchScope::Project(Id::new_v4()).covers(&ticket));
    }
}
