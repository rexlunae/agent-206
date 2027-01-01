//! A project's tickets on the Work board: grouped by status (TKT-090), and
//! in motion, by who holds each one now and how it last changed hands
//! (TKT-094). Each reads its own pages, read again whenever the gateway
//! records a change.
use super::{
    TicketGroup, decode_page, last_handoff, new::NewTicketDialog, party_from, party_name,
    party_value, waiting_text,
};
use crate::{
    agent_files::Toggle,
    call,
    error::ErrorNotice,
    forms::PageSection,
    fresh::{Fresh, Read, use_fresh_read},
};
use a206_core::Command;
use a206_core::tickets::{MAX_PAGE, Party, TicketPage, TicketQuery, TicketStatus, TicketSummary};
use a206_core::words::{held_for, party_mid, team_name};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;

/// Which of a project's tickets the Tickets tab reads: the open ones, or
/// every one.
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

/// The tickets In motion reads: open and out of the backlog, so neither the
/// backlog nor closed tickets take its pages.
fn moving_query(project: Uuid) -> TicketQuery {
    TicketQuery {
        project,
        statuses: TicketStatus::ALL
            .into_iter()
            .filter(|status| status.is_open() && *status != TicketStatus::Backlog)
            .collect(),
        limit: MAX_PAGE,
        ..TicketQuery::default()
    }
}

/// The first `pages` pages of what `query` matches, newest first, as one
/// page whose `next` reads on past them.
fn read_pages(query: TicketQuery, pages: u32) -> Read<TicketPage> {
    Box::pin(async move {
        let mut all = TicketPage {
            tickets: Vec::new(),
            next: None,
        };
        let mut before = None;
        for _ in 0..pages.max(1) {
            let query = TicketQuery {
                before,
                ..query.clone()
            };
            let page = call(Command::Tickets { query })
                .await
                .and_then(decode_page)?;
            all.tickets.extend(page.tickets);
            all.next = page.next;
            match page.next {
                Some(next) => before = Some(next),
                None => break,
            }
        }
        Ok(all)
    })
}

/// As many pages of a ticket list as the user has asked to see, read again
/// whenever the gateway records a change.
fn use_pages(query: impl Fn() -> TicketQuery + 'static) -> (Fresh<TicketPage>, Signal<u32>) {
    let pages = use_signal(|| 1u32);
    let tickets = use_fresh_read(true, move || read_pages(query(), *pages.peek()));
    (tickets, pages)
}

/// The two ticket tabs of a project's Work board.
#[component]
pub(crate) fn TicketsBoard(project: Uuid) -> Element {
    let agents = crate::agents::use_agents();
    rsx! {
        TabPanel { value: "tickets", keep_mounted: true, Board { project, agents } }
        TabPanel { value: "motion", keep_mounted: true, InMotion { project, agents } }
    }
}

/// Reads one more page of `tickets`, when there is one.
#[component]
fn Older(tickets: Fresh<TicketPage>, pages: Signal<u32>) -> Element {
    let mut pages = pages;
    let page = tickets.value.read();
    let Some(page) = page.as_ref().filter(|page| page.next.is_some()) else {
        return rsx! {};
    };
    let shown = page.tickets.len();
    rsx! { Cluster {
        Text { tone: TextTone::Muted, "Showing the newest {shown}." }
        Button { variant: ButtonVariant::Ghost, size: ButtonSize::Sm,
            onclick: move |_| { pages += 1; tickets.reload(); },
            "Show older tickets" }
    } }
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
fn Board(project: Uuid, agents: Fresh<a206_core::Agents>) -> Element {
    let mut creating = use_signal(|| false);
    let mut closed = use_signal(|| false);
    let mut layout = use_signal(|| "board".to_owned());
    let layout_group = Id::try_from(format!("ticket-board-layout-{project}")).ok();
    let (tickets, mut pages) = use_pages(move || query(project, *closed.peek()));
    let now = crate::catalogs::now();
    let page = tickets.value.read().clone();
    let names = agents.value.read().clone();
    rsx! { PageSection { title: "Tickets",
        note: "Work orders: who is doing what in this project, by status. Open one to see who has held it, its acceptance criteria and its history.",
        actions: rsx! {
            Cluster { gap: ClusterGap::S2,
                if let Some(group_id) = layout_group {
                    Segmented {
                        legend: name!("Ticket view layout"),
                        segments: Segments::Single {
                            name: group_id,
                            value: Some(layout()),
                            onchange: Some(EventHandler::new(move |next: String| layout.set(next))),
                        },
                        Segment { value: "board", "Board" }
                        Segment { value: "list", "List" }
                    }
                }
                Button { variant: ButtonVariant::Primary, size: ButtonSize::Sm, aria_haspopup: "dialog", aria_label: "New ticket",
                    onclick: move |_| creating.set(true),
                    Icon { name: IconName::Plus, size: IconSize::Sm } "New ticket" }
            }
        },
        Toggle { label: rsx! { "Show done and cancelled tickets" }, selected: closed(),
            onchange: move |show: bool| { closed.set(show); pages.set(1); tickets.reload(); } }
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
            Some(page) => {
                let count_of = |status: TicketStatus| {
                    page.tickets.iter().filter(|t| t.status == status).count()
                };
                let ready_count = count_of(TicketStatus::Ready);
                let active_count = count_of(TicketStatus::Active);
                let waiting_count = count_of(TicketStatus::Waiting);
                let review_count = count_of(TicketStatus::Review);
                let is_board = layout() == "board";
                rsx! {
                    GridAuto {
                        Metric { label: name!("Ready tickets"), title: rsx! { "Ready" },
                            value: Some(ready_count as f64), display: ready_count.to_string() }
                        Metric { label: name!("Active tickets"), title: rsx! { "Active" },
                            value: Some(active_count as f64), display: active_count.to_string() }
                        Metric { label: name!("Waiting tickets"), title: rsx! { "Waiting" },
                            status: (waiting_count > 0).then(|| rsx! { Badge { tone: BadgeTone::Warning, dot: true, "Blocked" } }),
                            value: Some(waiting_count as f64), display: waiting_count.to_string() }
                        Metric { label: name!("In review tickets"), title: rsx! { "In review" },
                            value: Some(review_count as f64), display: review_count.to_string() }
                    }
                    if is_board {
                        div { class: "a206-kanban-board",
                            for status in TicketStatus::ALL {
                                {
                                    let rows: Vec<_> = page.tickets.iter()
                                        .filter(|t| t.status == status)
                                        .map(|t| (t.clone(), Some(beside(t, names.as_ref()))))
                                        .collect();
                                    (!rows.is_empty()).then(|| rsx! {
                                        Card { key: "{status:?}", variant: CardVariant::Subtle, class: "a206-kanban-col",
                                            CardBody {
                                                TicketGroup { title: status.label(), now, rows }
                                            }
                                        }
                                    })
                                }
                            }
                        }
                    } else {
                        for status in TicketStatus::ALL {
                            TicketGroup { key: "{status:?}", title: status.label(), now,
                                rows: page.tickets.iter().filter(|t| t.status == status)
                                    .map(|t| (t.clone(), Some(beside(t, names.as_ref())))).collect::<Vec<_>>() }
                        }
                    }
                    Older { tickets, pages }
                }
            }
        }
        if creating() {
            NewTicketDialog { project, onclose: move |_| creating.set(false) }
        }
    } }
}

/// Before a manager's ID, in the choice of whose tickets show.
const TEAM: &str = "team:";

/// Every open ticket that is not in the backlog, by who holds it now, so
/// work can be followed as it passes from agent to agent.
#[component]
fn InMotion(project: Uuid, agents: Fresh<a206_core::Agents>) -> Element {
    let (tickets, pages) = use_pages(move || moving_query(project));
    let mut only = use_signal(String::new);
    let now = crate::catalogs::now();
    let names = agents.value.read().clone();
    let moving: Vec<TicketSummary> = tickets
        .value
        .read()
        .iter()
        .flat_map(|page| page.tickets.iter())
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
    // A holder chosen before its last ticket moved on stays offered, so the
    // filter says it now holds nothing rather than hiding everyone.
    let chosen = only();
    // A manager's team is chosen as a whole (TKT-094).
    let team = chosen.strip_prefix(TEAM).map(|manager| {
        let manager = names.as_ref().and_then(|names| names.get(manager));
        manager.map_or_else(Vec::new, |manager| manager.team().to_vec())
    });
    let picked = |holder: &Party| match &team {
        Some(team) => holder
            .agent()
            .is_some_and(|id| team.iter().any(|m| m == id)),
        None => chosen.is_empty() || party_value(holder) == chosen,
    };
    let nobody = !holders.iter().any(picked);
    let gone = (nobody && team.is_none() && !chosen.is_empty()).then(|| party_from(&chosen));
    let choices: Vec<SelectChoice> = std::iter::once(SelectChoice::new("", "Everyone"))
        .chain(holders.iter().map(|holder| {
            SelectChoice::new(party_value(holder), party_name(holder, names.as_ref()))
        }))
        .chain(gone.iter().map(|holder| {
            SelectChoice::new(party_value(holder), party_name(holder, names.as_ref()))
        }))
        .chain(
            names
                .iter()
                .flat_map(|names| &names.agents)
                .filter(|agent| !agent.team().is_empty())
                .map(|agent| {
                    SelectChoice::new(format!("{TEAM}{}", agent.id), team_name(&agent.name))
                }),
        )
        .collect();
    let shown: Vec<&Party> = holders.iter().filter(|holder| picked(holder)).collect();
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
        if moving.is_empty() && tickets.value.read().is_some() {
            Text { tone: TextTone::Muted, "No ticket is moving: none is ready, active, waiting or in review." }
        }
        if let Some(holder) = &gone {
            Text { tone: TextTone::Muted, "{party_name(holder, names.as_ref())} holds no moving ticket now. Choose Everyone to see the rest." }
        }
        if nobody && team.is_some() {
            Text { tone: TextTone::Muted, "The team holds no moving ticket now. Choose Everyone to see the rest." }
        }
        for holder in shown {
            TicketGroup { key: "{party_value(holder)}", title: party_name(holder, names.as_ref()), now,
                rows: moving.iter().filter(|t| &t.assignee == holder)
                    .map(|t| (t.clone(), Some(motion_detail(t, now, names.as_ref())))).collect::<Vec<_>>() }
        }
        Older { tickets, pages }
    } }
}

/// Beside a ticket in motion: whose it is, when another holds it for them,
/// what it waits on, and how it last changed hands (TKT-094).
fn motion_detail(ticket: &TicketSummary, now: u64, agents: Option<&a206_core::Agents>) -> String {
    let mut parts = Vec::new();
    parts.extend(held_for(ticket, agents));
    if let Some(on) = &ticket.waiting {
        parts.push(waiting_text(on));
    }
    if parts.is_empty() {
        parts.push("Its owner holds it".to_owned());
    }
    if let Some(last) = &ticket.last_held {
        parts.push(last_handoff(last, now, agents));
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

    #[test]
    fn in_motion_reads_neither_the_backlog_nor_closed_tickets() {
        let statuses = moving_query(Uuid::new_v4()).statuses;
        assert!(!statuses.contains(&TicketStatus::Backlog));
        assert!(statuses.iter().all(|status| status.is_open()));
        assert!(statuses.contains(&TicketStatus::Review));
    }
}
