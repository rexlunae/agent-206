//! A project's tickets on the Work board: grouped by status (TKT-090), and
//! in motion, by who holds each one now (TKT-094). Both read one list,
//! read again whenever the gateway records a change.
use super::{
    TicketGroup, decode_page, new::NewTicketDialog, party_mid, party_name, party_value,
    waiting_text,
};
use crate::{
    agent_files::Toggle,
    error::ErrorNotice,
    forms::PageSection,
    fresh::{Fresh, use_fresh},
};
use a206_core::Command;
use a206_core::tickets::{MAX_PAGE, Party, TicketPage, TicketQuery, TicketStatus, TicketSummary};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;

/// Which of a project's tickets to read: the open ones, or every one.
fn query(project: Uuid, closed: bool) -> TicketQuery {
    TicketQuery {
        project,
        statuses: if closed {
            TicketStatus::ALL.into_iter().collect()
        } else {
            BTreeSet::new()
        },
        limit: MAX_PAGE,
        ..TicketQuery::default()
    }
}

/// The two ticket tabs of a project's Work board, sharing one read.
#[component]
pub(crate) fn TicketsBoard(project: Uuid) -> Element {
    let closed = use_signal(|| false);
    let tickets = use_fresh(
        true,
        move || Command::Tickets {
            query: query(project, *closed.peek()),
        },
        decode_page,
    );
    let agents = crate::agents::use_agents();
    rsx! {
        TabPanel { value: "tickets", keep_mounted: true, Board { project, tickets, closed, agents } }
        TabPanel { value: "motion", keep_mounted: true, InMotion { project, tickets, agents } }
    }
}

/// What to say beside a ticket on the board: who has it, and what it waits on.
fn beside(ticket: &TicketSummary, agents: Option<&a206_core::Agents>) -> String {
    let with = format!("With {}", party_mid(&ticket.assignee, agents));
    match &ticket.waiting {
        Some(on) => format!("{with} · {}", waiting_text(on)),
        None => with,
    }
}

#[component]
fn Board(
    project: Uuid,
    tickets: Fresh<TicketPage>,
    closed: Signal<bool>,
    agents: Fresh<a206_core::Agents>,
) -> Element {
    let mut creating = use_signal(|| false);
    let mut closed = closed;
    let now = crate::catalogs::now();
    let page = tickets.value.read().clone();
    let names = agents.value.read().clone();
    rsx! { PageSection { title: "Tickets",
        note: "Work orders: who is doing what in this project, by status. Open one to see who has held it, its acceptance criteria and its history.",
        actions: rsx! {
            Button { variant: ButtonVariant::Primary, size: ButtonSize::Sm, aria_haspopup: "dialog", aria_label: "New ticket",
                onclick: move |_| creating.set(true),
                Icon { name: IconName::Plus, size: IconSize::Sm } "New ticket" }
        },
        Toggle { label: rsx! { "Show done and cancelled tickets" }, selected: closed(),
            onchange: move |show: bool| { closed.set(show); tickets.reload(); } }
        if let Some(report) = (tickets.failure)() {
            ErrorNotice { report, title: "Tickets unavailable".to_string() }
        }
        match page {
            None => rsx! { Text { tone: TextTone::Muted, "Reading the tickets…" } },
            Some(page) if page.tickets.is_empty() => rsx! {
                EmptyState { compact: true, icon: rsx! { Icon { name: IconName::Check } },
                    title: rsx! { "No tickets yet" },
                    body: rsx! { "A ticket assigns a piece of this project's work to an agent, or to you, and follows it until it is done." } }
            },
            Some(page) => rsx! {
                for status in TicketStatus::ALL {
                    TicketGroup { key: "{status:?}", title: status.label(), now,
                        rows: page.tickets.iter().filter(|t| t.status == status)
                            .map(|t| (t.clone(), Some(beside(t, names.as_ref())))).collect::<Vec<_>>() }
                }
                if page.next.is_some() {
                    Text { tone: TextTone::Muted, "Showing the newest {page.tickets.len()} tickets." }
                }
            },
        }
        if creating() {
            NewTicketDialog { project, onclose: move |_| creating.set(false) }
        }
    } }
}

/// Every open ticket that is not in the backlog, by who holds it now, so
/// work can be followed as it passes from agent to agent.
#[component]
fn InMotion(
    project: Uuid,
    tickets: Fresh<TicketPage>,
    agents: Fresh<a206_core::Agents>,
) -> Element {
    let mut only = use_signal(String::new);
    let now = crate::catalogs::now();
    let names = agents.value.read().clone();
    let moving: Vec<TicketSummary> = tickets
        .value
        .read()
        .iter()
        .flat_map(|page| page.tickets.iter())
        .filter(|t| t.status.is_open() && t.status != TicketStatus::Backlog)
        .cloned()
        .collect();
    // Each holder once, in the order first met.
    let mut holders: Vec<Party> = Vec::new();
    for ticket in &moving {
        if !holders.contains(&ticket.assignee) {
            holders.push(ticket.assignee.clone());
        }
    }
    holders.sort_by_key(|holder| party_name(holder, names.as_ref()));
    let choices: Vec<SelectChoice> = std::iter::once(SelectChoice::new("", "Everyone"))
        .chain(holders.iter().map(|holder| {
            SelectChoice::new(party_value(holder), party_name(holder, names.as_ref()))
        }))
        .collect();
    let chosen = only();
    let shown: Vec<&Party> = holders
        .iter()
        .filter(|holder| chosen.is_empty() || party_value(holder) == chosen)
        .collect();
    let only_value = use_memo(move || Some(only()));
    rsx! { PageSection { title: "In motion",
        note: "Open tickets by who holds them now. As a ticket is handed on, it moves to its new holder here.",
        actions: rsx! {
            Select { label: name!("Holder"), value: ReadSignal::from(only_value), options: choices,
                onchange: move |value: String| only.set(value) }
        },
        if let Some(report) = (tickets.failure)() {
            ErrorNotice { report, title: "Tickets unavailable".to_string() }
        }
        if moving.is_empty() {
            Text { tone: TextTone::Muted, "No ticket is moving: none is ready, active, waiting or in review." }
        }
        for holder in shown {
            TicketGroup { key: "{party_value(holder)}", title: party_name(holder, names.as_ref()), now,
                rows: moving.iter().filter(|t| &t.assignee == holder)
                    .map(|t| (t.clone(), Some(motion_detail(t, names.as_ref())))).collect::<Vec<_>>() }
        }
    } }
}

/// Beside a ticket in motion: whose it is, when another holds it for them,
/// and what it waits on.
fn motion_detail(ticket: &TicketSummary, agents: Option<&a206_core::Agents>) -> String {
    let mut parts = Vec::new();
    if ticket.owner != ticket.assignee {
        parts.push(format!("For {}", party_mid(&ticket.owner, agents)));
    }
    if let Some(on) = &ticket.waiting {
        parts.push(waiting_text(on));
    }
    if parts.is_empty() {
        parts.push("Its owner holds it".to_owned());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_tickets_are_read_only_when_asked_for() {
        let project = Uuid::new_v4();
        assert!(query(project, false).statuses.is_empty());
        assert_eq!(query(project, true).statuses.len(), TicketStatus::ALL.len());
        assert_eq!(query(project, true).limit, MAX_PAGE);
    }
}
