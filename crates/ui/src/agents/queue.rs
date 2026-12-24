//! An agent's queue (TKT-095): its tickets grouped as it works them, read
//! fresh and read again whenever the gateway records a change, so a ticket
//! handed to it appears without a reload.
use crate::{
    error::ErrorNotice,
    forms::PageSection,
    fresh::{unexpected, use_fresh},
    tickets::{TicketGroup, asked, party_name},
};
use a206_core::{AgentQueue, Command, ErrorReport, Reply, words::held_up};
use fc_dioxus::prelude::*;

fn decode_queue(reply: Reply) -> Result<AgentQueue, ErrorReport> {
    match reply {
        Reply::AgentQueue(queue) => Ok(*queue),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("an agent's queue")),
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
    let agents = super::use_agents();
    let now = crate::catalogs::now();
    let shown = queue.value.read().clone();
    let names = agents.value.read().clone();
    let agents_known = names.clone();
    let with = move |tickets: &[a206_core::tickets::TicketSummary],
                     say: fn(&a206_core::tickets::TicketSummary) -> &a206_core::tickets::Party,
                     prefix: &str| {
        asked(tickets, agents_known.as_ref(), |ticket| {
            Some(format!(
                "{prefix} {}",
                party_name(say(ticket), agents_known.as_ref())
            ))
        })
    };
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
            Some(q) if q.is_empty() => rsx! {
                EmptyState { compact: true, icon: rsx! { Icon { name: IconName::Check } },
                    title: rsx! { "Nothing queued" },
                    body: rsx! { "Tickets assigned to this agent, and tickets it reviews, show here." } }
            },
            Some(q) => rsx! {
                TicketGroup { title: "Active", rows: asked(&q.active, names.as_ref(), |_| None), now }
                TicketGroup { title: "Ready", rows: asked(&q.ready, names.as_ref(), |_| None), now, ordered: true }
                TicketGroup { title: "Waiting", now,
                    rows: q.waiting.iter().flat_map(|w| asked(std::slice::from_ref(&w.ticket), names.as_ref(), |_| Some(held_up(w.on.as_ref(), w.blocked)))).collect::<Vec<_>>() }
                TicketGroup { title: "In review", rows: with(&q.in_review, |t| &t.assignee, "Reviewer:"), now }
                TicketGroup { title: "Reviewing", rows: with(&q.reviewing, |t| &t.owner, "For"), now }
                TicketGroup { title: "Recently closed", rows: asked(&q.recently_closed, names.as_ref(), |_| None), now }
            },
        }
    } }
}
