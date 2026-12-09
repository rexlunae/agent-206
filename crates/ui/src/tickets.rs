//! Tickets: work orders that assign an agent, or the user, to a piece of a
//! project's work (docs/spec/tickets.md). They live in the gateway's
//! database, not the snapshot, so views read them fresh and follow changes.
use a206_core::tickets::{TicketPriority, TicketSummary, WaitingOn};
use fc_dioxus::prelude::*;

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
/// been in its status, and `detail` beside that.
#[component]
pub(crate) fn TicketRow(
    ticket: TicketSummary,
    now: u64,
    #[props(default)] detail: Option<String>,
) -> Element {
    let held = duration(now.saturating_sub(ticket.status_since));
    let line = match detail {
        Some(detail) => format!("{} for {held} · {detail}", ticket.status.label()),
        None => format!("{} for {held}", ticket.status.label()),
    };
    rsx! { ListItem {
        overline: rsx! { "{ticket.key}" },
        headline: rsx! { "{ticket.title}" },
        supporting: rsx! { "{line}" },
        trailing: rsx! { Badge { tone: priority_tone(ticket.priority), "{ticket.priority.label()}" } },
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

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
