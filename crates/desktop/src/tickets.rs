//! Tickets: work orders that assign a piece of a project's work to an agent
//! or to the user. This is what the board, an agent's queue and the ticket's
//! own dialog share.
pub mod dialog;
pub mod form;

use crate::gateway;
use crate::pages::Shell;
use crate::ui::{self, Colors, Pressable as _, Shades as _, Tone};
use a206_core::tickets::{
    Party, StatusChange, TicketChange, TicketKind, TicketPage, TicketPriority, TicketStatus,
    TicketSummary, WaitingOn,
};
use a206_core::words::{
    duration, held_for, last_handoff, party_name, takes_tickets, ticket_moves, waiting_text,
};
use a206_core::{Agents, ErrorReport, Id, Reply, Snapshot};
use future_css_gpui::IconName;
use future_css_gpui::components::{Icon, IconSize};
use gpui_kit::prelude::*;
use gpui_kit::{App, ClickEvent, Div, FontWeight, SharedString, div, px};

pub fn page(reply: Reply) -> Result<TicketPage, ErrorReport> {
    match reply {
        Reply::Tickets(page) => Ok(page),
        _ => Err(gateway::unexpected("tickets")),
    }
}

pub fn status_tone(status: TicketStatus) -> Tone {
    match status {
        TicketStatus::Backlog | TicketStatus::Cancelled => Tone::Neutral,
        TicketStatus::Ready => Tone::Info,
        TicketStatus::Active => Tone::Accent,
        TicketStatus::Waiting | TicketStatus::Review => Tone::Warning,
        TicketStatus::Done => Tone::Success,
    }
}

pub fn priority_tone(priority: TicketPriority) -> Tone {
    match priority {
        TicketPriority::Low | TicketPriority::Normal => Tone::Neutral,
        TicketPriority::High => Tone::Warning,
        TicketPriority::Urgent => Tone::Danger,
    }
}

/// Whom a project's tickets can go to: the user, then its agents that take
/// tickets, the default one first.
pub fn holders(snapshot: &Snapshot, project: Id, agents: Option<&Agents>) -> Vec<Party> {
    let mut staffed: Vec<_> = snapshot
        .staffing
        .iter()
        .filter(|s| s.project == project && takes_tickets(&s.agent, agents))
        .collect();
    staffed.sort_by_key(|staffing| !staffing.default);
    std::iter::once(Party::User)
        .chain(staffed.iter().map(|s| Party::Agent(s.agent.clone())))
        .collect()
}

/// `parties` with their names, to choose among.
pub fn named(parties: &[Party], agents: Option<&Agents>) -> Vec<(Party, SharedString)> {
    parties
        .iter()
        .map(|party| (party.clone(), party_name(party, agents).into()))
        .collect()
}

/// What moving a ticket to another status takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Move {
    Change(TicketChange),
    /// Cancelling asks why first.
    Cancel,
}

/// How the user moves a `from` ticket to `to`, if they can: only the gateway
/// makes one active.
pub fn moving(from: TicketStatus, to: TicketStatus) -> Option<Move> {
    if from == to {
        return None;
    }
    let wanted = |change: &StatusChange| match to {
        TicketStatus::Backlog => *change == StatusChange::Backlog,
        TicketStatus::Ready => matches!(change, StatusChange::Ready | StatusChange::Reopen),
        TicketStatus::Waiting => *change == StatusChange::Wait(WaitingOn::User),
        TicketStatus::Done => *change == StatusChange::Done,
        TicketStatus::Active | TicketStatus::Review | TicketStatus::Cancelled => false,
    };
    match to {
        TicketStatus::Cancelled => from.is_open().then_some(Move::Cancel),
        TicketStatus::Review => matches!(from, TicketStatus::Ready | TicketStatus::Active)
            .then_some(Move::Change(TicketChange::Submit)),
        _ => ticket_moves(from)
            .into_iter()
            .map(|(change, _)| change)
            .find(wanted)
            .map(|change| Move::Change(TicketChange::Status(change))),
    }
}

/// A ticket another one names, until it is read.
const UNNAMED: &str = "Another ticket";

/// What a ticket is called where another one names it.
pub fn called(key: &str, title: &str) -> SharedString {
    format!("{key} · {title}").into()
}

/// The user or an agent, as an icon and a name.
pub fn holder(id: impl std::fmt::Display, party: &Party, agents: Option<&Agents>, cx: &App) -> Div {
    let c = Colors::of(cx);
    let (icon, color) = match party {
        Party::User => (IconName::User, c.warning_text),
        Party::Agent(_) => (IconName::Sparkles, c.accent_text),
    };
    div()
        .flex()
        .items_center()
        .gap_1()
        .min_w_0()
        .child(
            Icon::new(SharedString::from(format!("holder-{id}")), icon)
                .size(IconSize::Sm)
                .color(color)
                .decorative(),
        )
        .child(ui::clipped(party_name(party, agents)))
}

/// A ticket in a list, with `words` and how long it is so; it opens the
/// ticket.
pub fn row(
    shell: &Shell,
    ticket: &TicketSummary,
    words: &str,
    cx: &App,
) -> impl IntoElement + use<> {
    let (shell, id) = (shell.clone(), ticket.id);
    let since = duration(ui::now().saturating_sub(ticket.status_since));
    let selector = format!("ticket:{}", ticket.key);
    ui::row(format!("ticket-row-{id}"), cx)
        .debug_selector(move || selector)
        .pressable(cx)
        .child(
            div()
                .size(px(8.))
                .flex_none()
                .rounded_full()
                .bg(status_tone(ticket.status).fill(&Colors::of(cx))),
        )
        .child(ui::small(ticket.key.clone(), cx).flex_none())
        .child(ui::clipped(ticket.title.clone()))
        .when(ticket.priority != TicketPriority::Normal, |row| {
            let tone = priority_tone(ticket.priority);
            row.child(ui::chip(ticket.priority.label(), tone, cx))
        })
        .child(ui::small(format!("{words} · {since}"), cx).flex_none())
        .on_click(move |_: &ClickEvent, window, cx| dialog::open(&shell, id, window, cx))
}

/// What a ticket's card says beside its title.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Beside {
    /// Who holds it.
    Holder,
    /// Its status.
    Status,
}

/// A ticket on a board.
pub fn card(ticket: &TicketSummary, beside: Beside, agents: Option<&Agents>, cx: &App) -> Div {
    let c = Colors::of(cx);
    let since = duration(ui::now().saturating_sub(ticket.status_since));
    let foot = match beside {
        Beside::Holder => holder(ticket.id, &ticket.assignee, agents, cx)
            .flex_1()
            .into_any_element(),
        Beside::Status => div()
            .flex_1()
            .flex()
            .child(ui::status_pill(
                ticket.status.label(),
                status_tone(ticket.status),
                cx,
            ))
            .into_any_element(),
    };
    // Waiting on the user already shows as the user holding it.
    let waiting = ticket
        .waiting
        .as_ref()
        .filter(|on| **on != WaitingOn::User)
        .map(waiting_text);
    // Under its holder, it says how it came to them.
    let came: Vec<String> = match beside {
        Beside::Holder => vec![],
        Beside::Status => held_for(ticket, agents)
            .into_iter()
            .chain(
                ticket
                    .last_held
                    .iter()
                    .map(|last| last_handoff(last, ui::now(), agents)),
            )
            .collect(),
    };
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .p_2p5()
        .rounded_md()
        .border_1()
        .border_color(c.card_border)
        .bg(c.surface)
        .text_color(c.text)
        .text_sm()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(ui::small(ticket.key.clone(), cx).flex_1())
                .when(ticket.kind == TicketKind::Goal, |row| {
                    row.child(ui::chip("Goal", Tone::Accent, cx))
                })
                .when(ticket.priority != TicketPriority::Normal, |row| {
                    row.child(ui::chip(
                        ticket.priority.label(),
                        priority_tone(ticket.priority),
                        cx,
                    ))
                }),
        )
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .line_clamp(3)
                .child(ticket.title.clone()),
        )
        .children(waiting.map(|words| {
            div()
                .text_xs()
                .text_color(c.warning_text)
                .line_clamp(2)
                .child(words)
        }))
        .when(!came.is_empty(), |card| {
            card.child(ui::small(came.join(" · "), cx).line_clamp(2))
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(foot)
                .child(ui::small(since, cx).flex_none()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_moves_only_where_the_user_can_send_it() {
        use TicketStatus::*;
        for from in TicketStatus::ALL {
            assert_eq!(moving(from, from), None);
            assert_eq!(moving(from, Active), None, "only the gateway starts work");
            assert_eq!(
                moving(from, Cancelled),
                from.is_open().then_some(Move::Cancel)
            );
            let submits = moving(from, Review) == Some(Move::Change(TicketChange::Submit));
            assert_eq!(submits, matches!(from, Ready | Active), "{from:?}");
        }
        let changed = |from, to| match moving(from, to) {
            Some(Move::Change(TicketChange::Status(status))) => Some(status),
            _ => None,
        };
        assert_eq!(changed(Done, Ready), Some(StatusChange::Reopen));
        assert_eq!(changed(Waiting, Ready), Some(StatusChange::Ready));
        assert_eq!(
            changed(Active, Waiting),
            Some(StatusChange::Wait(WaitingOn::User))
        );
        assert_eq!(changed(Done, Backlog), None);
    }
}
