//! Triggers (TRG-001): rules that, when their source fires, perform their
//! action for their target agent in their project. A trigger carries no
//! authority: each firing is checked against the target agent's staffing as
//! it is at that moment (TRG-002).
use crate::{
    ErrorReport, Id,
    extension::Args,
    schedule::Schedule,
    tickets::{Link, Party, Ticket, TicketKind, TicketPriority, TicketStatus},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Most triggers one gateway keeps (TRG-003).
pub const MAX_TRIGGERS: usize = 256;
/// Triggers an agent may hold that it added itself (TRG-061).
pub const MAX_AGENT_TRIGGERS: usize = 16;
/// Most firings of one trigger the gateway keeps in its history (TRG-090).
pub const MAX_FIRINGS: usize = 50;
/// How every comment a coalescing trigger adds to its open ticket begins
/// (TRG-072), followed by the trigger's name.
pub const FIRED_AGAIN: &str = "Trigger fired again: ";

/// Longest chain of ticket-event firings, each caused by a ticket change
/// the one before made; the next is refused (TRG-041).
pub const MAX_CHAIN: usize = 4;
/// Longest text a send-message action sends (TRG-080).
pub const MAX_MESSAGE: usize = 128 * 1024;
/// How every send-message firing's message begins, followed by the
/// trigger's name, its ID and the firing's ID (TRG-082).
pub const MESSAGE_HEADER: &str = "Trigger ";

/// The message a send-message firing `firing` of `trigger` sends: a line
/// naming both, then `text` unless it is blank, then what the source
/// reports under `heading`.
pub fn trigger_message(
    trigger: &Trigger,
    firing: Id,
    text: &str,
    report: Option<(&str, &str)>,
) -> String {
    let mut message = format!(
        "{MESSAGE_HEADER}\"{}\" ({}) fired, firing {firing}.",
        trigger.name, trigger.id
    );
    // A check's message may have no text of its own.
    if !text.trim().is_empty() {
        message.push_str(&format!("\n\n{text}"));
    }
    if let Some((heading, report)) = report {
        message.push_str(&format!("\n\n## {heading}\n\n{report}"));
    }
    message
}

/// What makes a trigger fire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TriggerSource {
    /// At a time, on an interval or on a cron expression (TRG-010).
    Clock { schedule: Schedule },
    /// On a clock, the checklist in `HEARTBEAT.md` at the project root,
    /// read as the target agent's staffing allows then (TRG-020). An empty
    /// checklist fires quiet; with a send-message action, a reply of
    /// exactly [`crate::schedule::HEARTBEAT_OK`] does too (TRG-022).
    Heartbeat { schedule: Schedule },
    /// On a clock, ask `extension` whether its declared trigger `check`
    /// fired, with `args` matching its declared parameters, under the target
    /// agent's staffing (TRG-030, TRG-031). Only the user adds these.
    ExtensionCheck {
        schedule: Schedule,
        extension: String,
        check: String,
        #[serde(default)]
        args: Args,
    },
    /// When a ticket of the trigger's project changes in one of the ways
    /// `on` names and matches `filter` (TRG-040).
    TicketEvent {
        on: BTreeSet<TicketChangeKind>,
        #[serde(default)]
        filter: TicketFilter,
    },
}
impl TriggerSource {
    /// The schedule a timed source fires on; `None` for a ticket-event one.
    pub fn schedule(&self) -> Option<&Schedule> {
        match self {
            Self::Clock { schedule }
            | Self::Heartbeat { schedule }
            | Self::ExtensionCheck { schedule, .. } => Some(schedule),
            Self::TicketEvent { .. } => None,
        }
    }
    /// Whether each firing first reads something, `HEARTBEAT.md` or an
    /// extension's report, that decides whether the action runs.
    pub fn checks(&self) -> bool {
        matches!(self, Self::Heartbeat { .. } | Self::ExtensionCheck { .. })
    }
}

/// What a send-message action of a heartbeat trigger asks for, before the
/// checklist (TRG-020, TRG-022).
pub const HEARTBEAT_ASK: &str = "Work through this checklist from HEARTBEAT.md now. Do not repeat tasks from earlier conversations that it does not list. If nothing needs attention, reply with exactly HEARTBEAT_OK and nothing else; otherwise reply with what needs attention and leave HEARTBEAT_OK out.";

/// A way a ticket changes that a ticket-event trigger fires on (TRG-040).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketChangeKind {
    Opened,
    /// Its status changed to this one.
    StatusChanged(TicketStatus),
    /// It closed, as Done or Cancelled.
    Closed,
    Commented,
}

/// Which tickets a ticket-event trigger fires on; an unset field matches
/// every ticket (TRG-040).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketFilter {
    #[serde(default)]
    pub assignee: Option<Party>,
    #[serde(default)]
    pub owner: Option<Party>,
    #[serde(default)]
    pub kind: Option<TicketKind>,
    #[serde(default)]
    pub priority: Option<TicketPriority>,
    #[serde(default)]
    pub parent: Option<Id>,
    /// A link target the ticket carries, exactly.
    #[serde(default)]
    pub link: Option<String>,
}
impl TicketFilter {
    pub fn matches(&self, ticket: &Ticket) -> bool {
        self.assignee.as_ref().is_none_or(|p| *p == ticket.assignee)
            && self.owner.as_ref().is_none_or(|p| *p == ticket.owner)
            && self.kind.is_none_or(|k| k == ticket.kind)
            && self.priority.is_none_or(|p| p == ticket.priority)
            && self.parent.is_none_or(|p| Some(p) == ticket.parent)
            && self
                .link
                .as_deref()
                .is_none_or(|l| ticket.links.iter().any(|link| link.target() == l))
    }
}

/// The ticket an open-ticket action opens (TRG-070). Its owner and
/// assignee are the trigger's target agent, and it starts Ready (TRG-071).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketTemplate {
    pub kind: TicketKind,
    pub title: String,
    pub brief: String,
    #[serde(default)]
    pub acceptance: Vec<String>,
    pub priority: TicketPriority,
    #[serde(default)]
    pub parent: Option<Id>,
    #[serde(default)]
    pub links: Vec<Link>,
}

fn coalesce_by_default() -> bool {
    true
}

/// What a trigger does when it fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TriggerAction {
    /// Open a ticket for the target agent from `template`. With `coalesce`
    /// (the default), a firing while the ticket this trigger opened last is
    /// still open comments on that ticket instead (TRG-072).
    OpenTicket {
        template: TicketTemplate,
        #[serde(default = "coalesce_by_default")]
        coalesce: bool,
    },
    /// Send `text` into `conversation`, one of the target agent's, as if
    /// the user typed it (TRG-080, TRG-081). With `deliver_to`, the run's
    /// reply is posted to that messenger destination (TRG-083).
    SendMessage {
        conversation: Id,
        /// 1–126 KiB; for a heartbeat or extension check, empty or at most
        /// 64 KiB, before what the source reports.
        text: String,
        #[serde(default)]
        deliver_to: Option<String>,
    },
}

/// Who added a trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerAuthor {
    #[default]
    User,
    /// The agent it targets (TRG-060).
    Agent(String),
}

/// How a firing went (TRG-090).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiringOutcome {
    /// It is still under way.
    Running,
    /// The source fired with nothing to act on.
    Quiet,
    /// It opened this ticket.
    Opened {
        ticket: Id,
    },
    /// It commented on this ticket, which it opened earlier and is still
    /// open, and woke its agent.
    Updated {
        ticket: Id,
    },
    Complete,
    Failed(ErrorReport),
    Cancelled,
    /// It did not act: the target agent's staffing did not allow it, or the
    /// action was refused.
    Refused(ErrorReport),
    /// The gateway stopped before it saw how the firing ended.
    Unrecorded,
}

/// One firing of a trigger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Firing {
    pub id: Id,
    /// When it fired, in Unix seconds.
    pub at: u64,
    /// When it was due, for a firing missed while the gateway was stopped
    /// (TRG-012); `None` when it fired on time or was fired by hand.
    #[serde(default)]
    pub due: Option<u64>,
    /// Whether the user fired it by hand (TRG-092).
    #[serde(default)]
    pub by_hand: bool,
    /// The ticket-event triggers whose firings led to this one, first to
    /// last; empty unless a ticket change fired it (TRG-041).
    #[serde(default)]
    pub chain: Vec<Id>,
    pub outcome: FiringOutcome,
    /// When it ended, in Unix seconds; `None` while it runs.
    #[serde(default)]
    pub ended: Option<u64>,
    /// For a send-message firing whose trigger has a messenger destination:
    /// how posting the run's reply went (TRG-083).
    #[serde(default)]
    pub delivery: Option<crate::schedule::Delivery>,
}
impl Firing {
    /// How late it fired, in seconds, when it was missed while the gateway
    /// was stopped.
    pub fn late_by(&self) -> Option<u64> {
        self.due.map(|due| self.at.saturating_sub(due))
    }
}

/// What the user sends to add or edit a trigger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerDraft {
    /// 1–200 bytes.
    pub name: String,
    pub project: Id,
    /// The target agent, staffed on `project`.
    pub agent: String,
    pub source: TriggerSource,
    pub action: TriggerAction,
}

/// Where a page of triggers ends: the last trigger's creation time and ID,
/// the order triggers are listed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TriggerCursor {
    pub created: u64,
    pub id: Id,
}

/// A page of triggers, oldest first, sized to fit one reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerPage {
    pub triggers: Vec<Trigger>,
    /// Pass as `after` for the next page; absent on the last.
    pub next: Option<TriggerCursor>,
}

/// A trigger (TRG-001).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trigger {
    pub id: Id,
    pub name: String,
    pub project: Id,
    pub agent: String,
    pub source: TriggerSource,
    pub action: TriggerAction,
    pub enabled: bool,
    pub author: TriggerAuthor,
    /// Unix seconds.
    pub created: u64,
    /// When it is next due, in Unix seconds; `None` when disabled or when
    /// it will not fire again.
    pub next: Option<u64>,
    /// The latest firing; the rest are in its history.
    pub last: Option<Firing>,
    /// The ticket its open-ticket action opened last, which a coalescing
    /// firing comments on while it is open.
    #[serde(default)]
    pub opened: Option<Id>,
    /// What an extension check's extension kept for its next check, at
    /// most [`crate::extension::MAX_TRIGGER_CURSOR`] bytes, saved only when
    /// a check's firing was not refused (TRG-032).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<serde_bytes::ByteBuf>,
    /// Changes with every edit, so an edit made from a stale copy is
    /// refused.
    pub revision: u64,
}
