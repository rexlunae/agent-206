//! An agent's queue (TKT-095): its tickets grouped as it works them, read
//! fresh and read again whenever the gateway records a change, so a ticket
//! handed to it appears without a reload.
use crate::{
    error::ErrorNotice,
    forms::PageSection,
    fresh::{unexpected, use_fresh},
    tickets::{TicketRow, waiting_text},
};
use a206_core::{
    AgentQueue, Command, ErrorReport, Reply,
    tickets::{AgentBlock, TicketSummary},
};
use fc_dioxus::prelude::*;

fn decode_queue(reply: Reply) -> Result<AgentQueue, ErrorReport> {
    match reply {
        Reply::AgentQueue(queue) => Ok(*queue),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("an agent's queue")),
    }
}

/// Why a ticket is held up, for the Waiting group.
fn held_up(on: Option<&a206_core::tickets::WaitingOn>, blocked: Option<AgentBlock>) -> String {
    match (blocked, on) {
        (Some(AgentBlock::Disabled), _) => "The agent is disabled".to_owned(),
        (Some(AgentBlock::NotStaffed), _) => "The agent is not staffed on its project".to_owned(),
        (None, Some(on)) => waiting_text(on),
        (None, None) => "Waiting".to_owned(),
    }
}

/// The agent's queue.
#[component]
pub(super) fn Queue(agent: String) -> Element {
    let queue = use_fresh(
        true,
        move || Command::AgentQueue {
            agent: agent.clone(),
        },
        decode_queue,
    );
    let now = crate::catalogs::now();
    let shown = queue.value.read().clone();
    rsx! { PageSection { title: "Queue",
        note: match &shown {
            Some(q) => format!("Working {} of at most {} tickets at once. Ready tickets are in the order it takes them.", q.active_count, q.max_active),
            None => "Its tickets, as it works them.".to_owned(),
        },
        if let Some(report) = (queue.failure)() {
            ErrorNotice { report, title: "Queue unavailable".to_string() }
            Cluster { Button { variant: ButtonVariant::Secondary, onclick: move |_| queue.reload(), "Try again" } }
        }
        match shown {
            None if (queue.failure)().is_some() => rsx! {},
            None => rsx! { Text { tone: TextTone::Muted, "Reading the queue…" } },
            Some(q) if is_empty(&q) => rsx! {
                EmptyState { compact: true, icon: rsx! { Icon { name: IconName::Check } },
                    title: rsx! { "Nothing queued" },
                    body: rsx! { "Tickets assigned to this agent, and tickets it reviews, show here." } }
            },
            Some(q) => rsx! {
                Group { title: "Active", rows: plain(&q.active), now }
                Group { title: "Ready", rows: plain(&q.ready), now, ordered: true }
                Group { title: "Waiting", now,
                    rows: q.waiting.iter().map(|w| (w.ticket.clone(), Some(held_up(w.on.as_ref(), w.blocked)))).collect::<Vec<_>>() }
                Group { title: "In review", rows: plain(&q.in_review), now }
                Group { title: "Reviewing", rows: plain(&q.reviewing), now }
                Group { title: "Recently closed", rows: plain(&q.recently_closed), now }
            },
        }
    } }
}

fn is_empty(queue: &AgentQueue) -> bool {
    queue.active.is_empty()
        && queue.ready.is_empty()
        && queue.waiting.is_empty()
        && queue.in_review.is_empty()
        && queue.reviewing.is_empty()
        && queue.recently_closed.is_empty()
}

/// One group of the queue, left out when it holds nothing.
#[component]
fn Group(
    title: &'static str,
    /// Each ticket, with what holds it up when that is worth saying.
    rows: Vec<(TicketSummary, Option<String>)>,
    now: u64,
    #[props(default)] ordered: bool,
) -> Element {
    if rows.is_empty() {
        return rsx! {};
    }
    rsx! { Stack {
        Text { strong { "{title}" } " " Badge { "{rows.len()}" } }
        List { divided: true, ordered,
            for (ticket, detail) in rows {
                TicketRow { key: "{ticket.id}", ticket, now, detail }
            }
        }
    } }
}

/// Tickets with nothing more to say about them.
fn plain(tickets: &[TicketSummary]) -> Vec<(TicketSummary, Option<String>)> {
    tickets
        .iter()
        .map(|ticket| (ticket.clone(), None))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::tickets::WaitingOn;

    #[test]
    fn a_blocked_agent_says_why_before_the_ticket_does() {
        assert_eq!(
            held_up(Some(&WaitingOn::User), Some(AgentBlock::Disabled)),
            "The agent is disabled"
        );
        assert_eq!(
            held_up(None, Some(AgentBlock::NotStaffed)),
            "The agent is not staffed on its project"
        );
        assert_eq!(held_up(Some(&WaitingOn::User), None), "Waiting on you");
    }
}
