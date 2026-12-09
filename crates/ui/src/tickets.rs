//! Tickets: work orders that assign an agent, or the user, to a piece of a
//! project's work (docs/spec/tickets.md). They live in the gateway's
//! database, not the snapshot, so views read them fresh and follow changes.
use crate::fresh::unexpected;
use a206_core::tickets::{
    Arrival, LastHeld, Party, Requester, TicketPriority, TicketStatus, TicketSummary, WaitingOn,
};
use a206_core::{Agents, ErrorReport, Reply};
use fc_dioxus::prelude::*;
use uuid::Uuid;

mod board;
mod dialog;
mod new;

pub(crate) use board::TicketsBoard;
pub(crate) use dialog::TicketDialog;

/// The ticket whose dialog is open, wherever it was opened from: a board, an
/// agent's queue. Shared by the shell, which shows the dialog.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Opened(pub(crate) Signal<Option<Uuid>>);
impl Opened {
    pub(crate) fn use_new() -> Self {
        Self(use_signal(|| None))
    }
}

fn decode_page(reply: Reply) -> Result<a206_core::tickets::TicketPage, ErrorReport> {
    match reply {
        Reply::Tickets(page) => Ok(page),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("a page of tickets")),
    }
}

/// Who `party` is, by name where the agent is known.
pub(crate) fn party_name(party: &Party, agents: Option<&Agents>) -> String {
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
pub(crate) fn takes_tickets(id: &str, agents: Option<&Agents>) -> bool {
    agents.is_none_or(|agents| agents.get(id).is_some_and(|agent| !agent.disabled))
}

/// Who `party` is, inside a sentence: "you" for the user.
pub(crate) fn party_mid(party: &Party, agents: Option<&Agents>) -> String {
    match party {
        Party::User => "you".to_owned(),
        Party::Agent(_) => party_name(party, agents),
    }
}

/// Who asked for a ticket, as a name.
pub(crate) fn requester_name(requester: &Requester, agents: Option<&Agents>) -> String {
    match requester {
        Requester::User => "You".to_owned(),
        Requester::Agent(id) => party_name(&Party::Agent(id.clone()), agents),
        Requester::Trigger(_) => "A trigger".to_owned(),
    }
}

/// Beside a ticket: who asked for it (TKT-095).
pub(crate) fn asked_by(ticket: &TicketSummary, agents: Option<&Agents>) -> String {
    let who = match &ticket.requester {
        Requester::User => "you".to_owned(),
        Requester::Agent(id) => party_name(&Party::Agent(id.clone()), agents),
        Requester::Trigger(_) => "a trigger".to_owned(),
    };
    format!("Asked for by {who}")
}

/// How a ticket last changed hands and how long ago (TKT-094).
pub(crate) fn last_handoff(last: &LastHeld, now: u64, agents: Option<&Agents>) -> String {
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
pub(crate) fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A party as a select's value, and back.
pub(crate) fn party_value(party: &Party) -> String {
    match party {
        Party::User => "user".to_owned(),
        Party::Agent(id) => format!("agent:{id}"),
    }
}
pub(crate) fn party_from(value: &str) -> Party {
    value
        .strip_prefix("agent:")
        .map_or(Party::User, |id| Party::Agent(id.to_owned()))
}

/// A status as a badge's colour.
pub(crate) fn status_tone(status: TicketStatus) -> BadgeTone {
    match status {
        TicketStatus::Backlog => BadgeTone::Neutral,
        TicketStatus::Ready => BadgeTone::Info,
        TicketStatus::Active => BadgeTone::Accent,
        TicketStatus::Waiting => BadgeTone::Warning,
        TicketStatus::Review => BadgeTone::Info,
        TicketStatus::Done => BadgeTone::Success,
        TicketStatus::Cancelled => BadgeTone::Neutral,
    }
}

/// How long `seconds` is, in its largest whole unit.
pub(crate) fn duration(seconds: u64) -> String {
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
pub(crate) fn waiting_text(on: &WaitingOn) -> String {
    match on {
        WaitingOn::User => "Waiting on you".to_owned(),
        WaitingOn::Tickets(tickets) if tickets.len() == 1 => "Waiting on another ticket".to_owned(),
        WaitingOn::Tickets(tickets) => format!("Waiting on {} tickets", tickets.len()),
        WaitingOn::Outside(what) => format!("Waiting: {what}"),
    }
}

pub(crate) fn priority_tone(priority: TicketPriority) -> BadgeTone {
    match priority {
        TicketPriority::Low => BadgeTone::Neutral,
        TicketPriority::Normal => BadgeTone::Info,
        TicketPriority::High => BadgeTone::Warning,
        TicketPriority::Urgent => BadgeTone::Danger,
    }
}

/// One ticket in a list: its key and title, its priority, how long it has
/// been in its status, and `detail` beside that. Where the shell shows
/// tickets, choosing the row opens the ticket.
#[component]
pub(crate) fn TicketRow(
    ticket: TicketSummary,
    now: u64,
    #[props(default)] detail: Option<String>,
) -> Element {
    let opened = try_use_context::<Opened>();
    let held = duration(now.saturating_sub(ticket.status_since));
    let line = match detail {
        Some(detail) => format!("{} for {held} · {detail}", ticket.status.label()),
        None => format!("{} for {held}", ticket.status.label()),
    };
    let id = ticket.id;
    let action = match opened {
        Some(Opened(mut open)) => {
            ListAction::Button(EventHandler::new(move |()| open.set(Some(id))))
        }
        None => ListAction::None,
    };
    rsx! { ListItem { action,
        overline: rsx! { "{ticket.key}" },
        headline: rsx! { "{ticket.title}" },
        supporting: rsx! { "{line}" },
        trailing: rsx! { Badge { tone: priority_tone(ticket.priority), "{ticket.priority.label()}" } },
    } }
}

/// One group of tickets under its name and count, left out when it holds
/// none. Each ticket comes with what to say beside it, if anything.
#[component]
pub(crate) fn TicketGroup(
    title: String,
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

/// Tickets in a queue, each with who asked for it after `say`'s words.
pub(crate) fn asked(
    tickets: &[TicketSummary],
    agents: Option<&Agents>,
    say: impl Fn(&TicketSummary) -> Option<String>,
) -> Vec<(TicketSummary, Option<String>)> {
    tickets
        .iter()
        .map(|ticket| {
            let asked = asked_by(ticket, agents);
            let detail = match say(ticket) {
                Some(said) => format!("{said} · {asked}"),
                None => asked,
            };
            (ticket.clone(), Some(detail))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn parties_round_trip_through_their_values() {
        for party in [Party::User, Party::Agent("user".into())] {
            assert_eq!(party_from(&party_value(&party)), party);
        }
        assert_eq!(party_value(&Party::User), "user");
    }

    #[test]
    fn durations_use_their_largest_whole_unit() {
        assert_eq!(duration(5), "under a minute");
        assert_eq!(duration(60), "1 minute");
        assert_eq!(duration(7_199), "1 hour");
        assert_eq!(duration(2 * 86_400), "2 days");
    }

    #[test]
    fn a_waiting_ticket_says_on_what() {
        assert_eq!(waiting_text(&WaitingOn::User), "Waiting on you");
        let two: BTreeSet<_> = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()].into();
        assert_eq!(
            waiting_text(&WaitingOn::Tickets(two)),
            "Waiting on 2 tickets"
        );
        assert_eq!(
            waiting_text(&WaitingOn::Outside("the vendor".into())),
            "Waiting: the vendor"
        );
    }
}

#[cfg(test)]
mod owner_tests {
    use super::{Arrival, LastHeld, Party, last_handoff, takes_tickets};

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
    fn a_disabled_agent_takes_no_tickets() {
        let mut agents = a206_core::Agents::default();
        let mut rae = a206_core::AgentSummary::from(&crate::agents::tests::agent("rae", "Rae"));
        agents.agents.push(rae.clone());
        assert!(takes_tickets("rae", Some(&agents)));
        rae.disabled = true;
        agents.agents[0] = rae;
        assert!(!takes_tickets("rae", Some(&agents)));
        assert!(!takes_tickets("nobody", Some(&agents)));
        assert!(takes_tickets("rae", None));
    }
}

#[cfg(test)]
mod app_tests {
    use super::Opened;
    use crate::agents::tests::{answers, staffed};
    use crate::route::tests::Live;
    use fc_dioxus::prelude::*;

    #[test]
    fn the_work_board_shows_tickets_by_status_and_by_holder() {
        let (snapshot, project) = staffed();
        let mut app = Live::app_answering(
            &format!("/work?project={project}"),
            snapshot,
            answers(project),
        );
        app.work();
        let html = app.html();
        // By status, each with who has it.
        assert!(html.contains("Tag the release"), "{html}");
        assert!(html.contains("With Rae Lindqvist"), "{html}");
        assert!(html.contains("With you · Waiting on you"), "{html}");
        // In motion: the same tickets under their holders.
        app.click_id("motion");
        let html = app.html();
        assert!(html.contains("Its owner holds it"), "{html}");
        // Each with how it last changed hands.
        assert!(
            html.contains(
                "For Rae Lindqvist · Waiting on you · Rae Lindqvist asked you 15 minutes ago"
            ),
            "{html}"
        );
        // The goals and work items are a tab of their own.
        assert!(html.contains("Goals and work items"), "{html}");
    }

    #[test]
    fn a_ticket_opens_with_its_trail_brief_and_criteria() {
        let (snapshot, project) = staffed();
        let answer = answers(project);
        // The active ticket, as the board lists it.
        let Some(a206_core::Reply::Tickets(page)) = answer(&a206_core::Command::Tickets {
            query: a206_core::tickets::TicketQuery {
                project,
                ..Default::default()
            },
        }) else {
            panic!("the stand-in lists tickets");
        };
        let active = page
            .tickets
            .iter()
            .find(|t| t.title == "Tag the release")
            .unwrap()
            .id;
        let mut app = Live::app_answering(&format!("/work?project={project}"), snapshot, answer);
        app.work();
        app.share(|Opened(mut open)| open.set(Some(active)));
        app.work();
        let html = app.html();
        assert!(html.contains("SHIP-3 · Tag the release"), "{html}");
        // The trail, from the user who opened it to Rae, who holds it now.
        assert!(html.contains("Who has held SHIP-3"), "{html}");
        assert!(html.contains("Opened, held 1 hour"), "{html}");
        assert!(
            html.contains("Assigned, holding it for 2 hours: Yours once CI is green"),
            "{html}"
        );
        // What is wanted, rendered, and how to tell it is done.
        assert!(html.contains("<strong>main</strong>"), "{html}");
        assert!(html.contains("0 of 1 checked"), "{html}");
        assert!(html.contains("The tag is signed"), "{html}");
        // Its unchecked criterion can be checked here, with evidence.
        assert!(html.contains("Criterion to check"), "{html}");
        assert!(html.contains("Check it"), "{html}");
        // What can be done with it.
        assert!(html.contains("Move to"), "{html}");
        assert!(html.contains("Add comment"), "{html}");
    }

    #[test]
    fn new_ticket_opens_a_form_owned_by_the_default_agent() {
        let (snapshot, project) = staffed();
        let mut app = Live::app_answering(
            &format!("/work?project={project}"),
            snapshot,
            answers(project),
        );
        app.work();
        app.click_named("New ticket");
        app.work();
        let html = app.html();
        assert!(html.contains("Acceptance criteria"), "{html}");
        assert!(html.contains("Open ticket"), "{html}");
        assert!(html.contains("Rae Lindqvist"), "{html}");
    }
}
