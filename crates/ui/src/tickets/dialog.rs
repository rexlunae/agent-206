//! One ticket, in a dialog over whatever it was opened from: who holds it
//! now and who held it before (its trail, TKT-093), what is wanted and how
//! to tell it is done, its history, and the changes the user makes to it
//! (TKT-096). It is read again whenever the gateway records a change, so a
//! handoff shows while the dialog is open.
use super::{
    Opened, party_from, party_mid, party_name, party_value, priority_tone, status_tone,
    takes_tickets, waiting_text,
};
use crate::{
    conversation::markdown::Markdown,
    error::ErrorNotice,
    fresh::{Fresh, unexpected, use_fresh},
    route::Route,
};
use a206_core::tickets::{
    Actor, Link, MAX_EVIDENCE, Party, Requester, StatusChange, TicketChange, TicketEdit,
    TicketEntry, TicketEvent, TicketKind, TicketPriority, TicketStatus, TicketTrail, TicketView,
    TrailStep, WaitingOn,
};
use a206_core::{Agents, Command, ErrorReport, Reply};
use fc_dioxus::prelude::*;
use uuid::Uuid;

fn decode_view(reply: Reply) -> Result<TicketView, ErrorReport> {
    match reply {
        Reply::Ticket(view) => Ok(*view),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("a ticket")),
    }
}

fn decode_trail(reply: Reply) -> Result<TicketTrail, ErrorReport> {
    match reply {
        Reply::TicketTrail(trail) => Ok(trail),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("a ticket's trail")),
    }
}

/// The open ticket's dialog, if one is open. The shell shows it.
#[component]
pub(crate) fn TicketDialog() -> Element {
    let Opened(mut open) = use_context::<Opened>();
    let Some(id) = open() else {
        return rsx! {};
    };
    rsx! { Ticket { key: "{id}", id, onclose: move |()| open.set(None) } }
}

/// The status changes the user can make from `status`. Active is the
/// gateway's to set (TKT-012); cancelling asks for a reason first.
fn moves(status: TicketStatus) -> Vec<(StatusChange, &'static str)> {
    match status {
        TicketStatus::Done | TicketStatus::Cancelled => vec![(StatusChange::Reopen, "Reopen")],
        TicketStatus::Backlog => vec![(StatusChange::Ready, "Ready"), (StatusChange::Done, "Done")],
        TicketStatus::Waiting => vec![
            (StatusChange::Ready, "Ready"),
            (StatusChange::Backlog, "Back to the backlog"),
            (StatusChange::Done, "Done"),
        ],
        TicketStatus::Ready | TicketStatus::Active | TicketStatus::Review => vec![
            (StatusChange::Backlog, "Back to the backlog"),
            (StatusChange::Wait(WaitingOn::User), "Waiting on you"),
            (StatusChange::Done, "Done"),
        ],
    }
}

#[component]
fn Ticket(id: Uuid, onclose: EventHandler<()>) -> Element {
    let view = use_fresh(true, move || Command::Ticket { id }, decode_view);
    let trail = use_fresh(true, move || Command::TicketTrail { id }, decode_trail);
    let shown = view.value.read().clone();
    match shown {
        Some(shown) => rsx! { Loaded { shown, view, trail, onclose } },
        None => {
            rsx! { Dialog { open: true, onclose: move |_| onclose.call(()), title: rsx! { "Ticket" }, size: DialogSize::Lg,
                if let Some(report) = (view.failure)() {
                    ErrorNotice { report, title: "Ticket unavailable".to_string() }
                } else {
                    Text { tone: TextTone::Muted, "Reading the ticket…" }
                }
            } }
        }
    }
}

/// The ticket once read, and what can be done with it.
#[component]
fn Loaded(
    shown: TicketView,
    view: Fresh<TicketView>,
    trail: Fresh<TicketTrail>,
    onclose: EventHandler<()>,
) -> Element {
    let TicketView {
        ticket,
        children,
        recent,
    } = shown;
    let id = ticket.id;
    let agents = crate::agents::use_agents();
    let navigator = use_navigator();
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut cancelling = use_signal(|| false);
    let mut reason = use_signal(String::new);
    let mut comment = use_signal(String::new);
    let mut picked = use_signal(|| None::<u32>);
    let mut evidence = use_signal(String::new);
    // Every change names the revision it read; a comment needs none.
    // Sent as the app's: a change made just before the dialog closes is
    // still seen through, and a refusal then reaches the shell.
    let state = use_context::<crate::State>();
    let mut change =
        move |change: TicketChange, revision: Option<u64>, after: Option<Signal<String>>| {
            busy.set(true);
            failure.set(None);
            let command = Command::ChangeTicket {
                id,
                expected_revision: revision,
                change,
            };
            crate::send_from(state, command, busy, failure, None, move |taken| {
                if taken {
                    if let Some(mut field) = after {
                        field.set(String::new());
                    }
                    cancelling.set(false);
                }
                // Read again whatever the outcome: a change whose answer
                // was lost may still have been made.
                view.reload();
                trail.reload();
            });
        };
    let names = agents.value.read().clone();
    let staffed = crate::use_snapshot(move |snapshot| {
        snapshot
            .staffing
            .iter()
            .map(|staffing| (staffing.project, staffing.agent.clone()))
            .collect::<Vec<_>>()
    });
    let owner_now = party_value(&ticket.owner);
    let owner_shown = use_memo(use_reactive!(|owner_now| Some(owner_now)));
    let priority_now = format!("{:?}", ticket.priority);
    let priority_shown = use_memo(use_reactive!(|priority_now| Some(priority_now)));
    let revision = Some(ticket.revision);
    let ready = !busy();
    // Whom it can be handed to: you, or an agent staffed on its project.
    let holders: Vec<Party> = std::iter::once(Party::User)
        .chain(
            staffed
                .read()
                .iter()
                .filter(|(project, agent)| {
                    *project == ticket.project && takes_tickets(agent, names.as_ref())
                })
                .map(|(_, agent)| Party::Agent(agent.clone())),
        )
        .chain((ticket.owner != Party::User).then(|| ticket.owner.clone()))
        .fold(Vec::new(), |mut all, party| {
            if !all.contains(&party) {
                all.push(party);
            }
            all
        });
    let owner_choices: Vec<SelectChoice> = holders
        .iter()
        .map(|party| SelectChoice::new(party_value(party), party_name(party, names.as_ref())))
        .collect();
    let edit = TicketEdit {
        title: ticket.title.clone(),
        brief: ticket.brief.clone(),
        priority: ticket.priority,
        parent: ticket.parent,
        depends_on: ticket.depends_on.clone(),
        links: ticket.links.clone(),
    };
    // The criteria still to check; a task is Done only once there are none.
    let unchecked: Vec<(u32, String)> = ticket
        .acceptance
        .iter()
        .filter(|c| c.check.is_none())
        .map(|c| (c.id, c.text.clone()))
        .collect();
    let blocked = blocks_done(ticket.kind, unchecked.len());
    let mut entries: Vec<MenuEntry> = moves(ticket.status)
        .into_iter()
        .map(|(to, label)| {
            let waits = blocked && to == StatusChange::Done;
            MenuEntry::Item {
                id: label.into(),
                label: if waits {
                    "Done, once every criterion is checked".into()
                } else {
                    label.into()
                },
                shortcut: None,
                danger: false,
                disabled: waits,
            }
        })
        .collect();
    if ticket.status.is_open() {
        entries.push(MenuEntry::Item {
            id: "cancel".into(),
            label: "Cancel…".into(),
            shortcut: None,
            danger: true,
            disabled: false,
        });
    }
    let status = ticket.status;
    let now = crate::catalogs::now();
    let criterion_now = picked()
        .filter(|id| unchecked.iter().any(|(open, _)| open == id))
        .or_else(|| unchecked.first().map(|(id, _)| *id));
    let criterion_value = criterion_now.map(|id| id.to_string());
    let criterion_shown = use_memo(use_reactive!(|criterion_value| criterion_value));
    let criterion_choices: Vec<SelectChoice> = unchecked
        .iter()
        .map(|(id, text)| SelectChoice::new(id.to_string(), text.clone()))
        .collect();
    let evidence_fits = {
        let evidence = evidence.read();
        !evidence.trim().is_empty() && evidence.len() <= MAX_EVIDENCE
    };
    let checked = ticket
        .acceptance
        .iter()
        .filter(|c| c.check.is_some())
        .count();
    rsx! { Dialog { open: true, onclose: move |_| onclose.call(()), size: DialogSize::Lg, scrollable: true,
        title: rsx! { "{ticket.key} · {ticket.title}" },
        description: rsx! { Cluster { tag: HtmlTag::Span, inline: true,
            Badge { tone: status_tone(ticket.status), "{ticket.status.label()}" }
            Badge { tone: priority_tone(ticket.priority), "{ticket.priority.label()} priority" }
            if ticket.kind == TicketKind::Goal { Badge { "Goal" } }
        } },
        footer: rsx! { Button { variant: ButtonVariant::Ghost, onclick: move |_| onclose.call(()), "Close" } },
        if let Some(report) = failure() {
            ErrorNotice { report, title: "Not changed".to_string(), dismiss: move |()| failure.set(None) }
        }
        DescriptionList {
            DescriptionItem { term: rsx! { "Held by" }, "{party_name(&ticket.assignee, names.as_ref())}" }
            DescriptionItem { term: rsx! { "Status" },
                "{ticket.status.label()} for {super::duration(now.saturating_sub(ticket.status_since))}"
                if let Some(on) = &ticket.waiting { " · {waiting_text(on)}" }
            }
            DescriptionItem { term: rsx! { "Asked for by" }, {requester_name(&ticket.requester, names.as_ref())} }
            if !ticket.acceptance.is_empty() {
                DescriptionItem { term: rsx! { "Acceptance" }, "{checked} of {ticket.acceptance.len()} checked" }
            }
            if !children.is_empty() {
                DescriptionItem { term: rsx! { "Its tickets" },
                    Cluster { for (status, count) in children.iter() { Badge { key: "{status:?}", tone: status_tone(*status), "{count} {status.label()}" } } }
                }
            }
        }
        Cluster {
            Field { label: rsx! { "Owner" },
                Select { label: name!("Ticket owner"), value: ReadSignal::from(owner_shown), options: owner_choices,
                    availability: Availability::enabled_when(ready && status.is_open()),
                    onchange: move |value: String| change(TicketChange::Assign { to: party_from(&value) }, revision, None) } }
            Field { label: rsx! { "Priority" },
                Select { label: name!("Ticket priority"), value: ReadSignal::from(priority_shown),
                    availability: Availability::enabled_when(ready && status.is_open()),
                    options: TicketPriority::ALL.into_iter().map(|p| SelectChoice::new(format!("{p:?}"), p.label())).collect(),
                    onchange: {
                        let edit = edit.clone();
                        move |value: String| {
                            if let Some(priority) = TicketPriority::ALL.into_iter().find(|p| format!("{p:?}") == value) {
                                change(TicketChange::Edit(TicketEdit { priority, ..edit.clone() }), revision, None);
                            }
                        }
                    } } }
            MenuButton { label: name!("Move the ticket"), entries, variant: ButtonVariant::Secondary,
                availability: Availability::enabled_when(ready),
                onselect: move |chosen: String| {
                    if chosen == "cancel" {
                        cancelling.set(true);
                    } else if let Some((to, _)) = moves(status).into_iter().find(|(_, label)| *label == chosen) {
                        change(TicketChange::Status(to), revision, None);
                    }
                },
                "Move to" Icon { name: IconName::ChevronDown, size: IconSize::Sm }
            }
        }
        if cancelling() {
            Field { label: rsx! { "Why cancel it" },
                Input { value: ReadSignal::from(reason), oninput: move |value| reason.set(value) } }
            Cluster {
                Button { variant: ButtonVariant::Ghost, onclick: move |_| cancelling.set(false), "Keep it" }
                Button { variant: ButtonVariant::Danger, availability: Availability::enabled_when(ready && !reason.read().trim().is_empty()),
                    onclick: move |_| change(TicketChange::Status(StatusChange::Cancel { reason: reason.peek().trim().to_owned() }), revision, Some(reason)),
                    "Cancel ticket" }
            }
        }
        Disclosure { open: true, summary: rsx! { "Trail" },
            hint: rsx! { "Everyone who has held it, in order" },
            match trail.value.read().clone() {
                Some(trail) => rsx! { Trail { trail, names: names.clone(), onopen: move |conversation: Uuid| {
                    onclose.call(());
                    navigator.push(Route::Chat { id: conversation, split: None, message: None });
                } } },
                None => match (trail.failure)() {
                    Some(report) => rsx! { ErrorNotice { report, title: "Trail unavailable".to_string() } },
                    None => rsx! { Text { tone: TextTone::Muted, "Reading the trail…" } },
                },
            }
        }
        if !ticket.brief.trim().is_empty() {
            Disclosure { open: true, summary: rsx! { "Brief" }, Markdown { source: ticket.brief.clone() } }
        }
        if !ticket.acceptance.is_empty() {
            Disclosure { open: true, summary: rsx! { "Acceptance criteria" },
                List { divided: true,
                    for criterion in ticket.acceptance.iter() {
                        ListItem { key: "{criterion.id}",
                            leading: rsx! { Icon { name: if criterion.check.is_some() { IconName::Success } else { IconName::Minus }, size: IconSize::Sm } },
                            leading_label: if criterion.check.is_some() { name!("Checked") } else { name!("Not checked") },
                            headline: rsx! { "{criterion.text}" },
                            supporting: criterion.check.as_ref().map(|check| rsx! { "{check.evidence}" }) }
                    }
                }
                if status.is_open() && !unchecked.is_empty() {
                    Field { label: rsx! { "Criterion to check" },
                        Select { label: name!("Criterion to check"), value: ReadSignal::from(criterion_shown), options: criterion_choices,
                            onchange: move |value: String| picked.set(value.parse().ok()) } }
                    Field { label: rsx! { "Evidence" }, hint: rsx! { "What was run or seen, and its result." },
                        Textarea { value: ReadSignal::from(evidence), oninput: move |value| evidence.set(value), rows: "2" } }
                    Cluster {
                        Button { variant: ButtonVariant::Secondary,
                            availability: Availability::enabled_when(ready && evidence_fits && criterion_now.is_some()),
                            onclick: move |_| if let Some(criterion) = criterion_now {
                                change(TicketChange::Check { criterion, evidence: evidence.peek().trim().to_owned() }, revision, Some(evidence));
                            },
                            "Check it" }
                    }
                }
            }
        }
        if !ticket.links.is_empty() {
            Disclosure { summary: rsx! { "Links" },
                List { for link in ticket.links.iter() {
                    ListItem { key: "{link.target()}", overline: rsx! { {link_kind(link)} }, headline: rsx! { code { "{link.target()}" } } }
                } }
            }
        }
        Disclosure { summary: rsx! { "History" }, hint: rsx! { "Newest first" },
            List { divided: true,
                for entry in recent.iter() {
                    ListItem { key: "{entry.seq}",
                        headline: rsx! { {describe(entry, names.as_ref())} },
                        supporting: rsx! { "{actor_name(&entry.by, names.as_ref())} · {super::duration(now.saturating_sub(entry.at))} ago" } }
                }
            }
        }
        Field { label: rsx! { "Comment" },
            Textarea { value: ReadSignal::from(comment), oninput: move |value| comment.set(value), rows: "2" } }
        Cluster {
            Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(ready && !comment.read().trim().is_empty()),
                onclick: move |_| change(TicketChange::Comment(comment.peek().trim().to_owned()), None, Some(comment)),
                "Add comment" }
        }
    } }
}

/// The ticket's holders in order, each with how it came to hold it and for
/// how long; a holder's conversation for the ticket opens from its step.
#[component]
fn Trail(trail: TicketTrail, names: Option<Agents>, onopen: EventHandler<Uuid>) -> Element {
    if trail.steps.is_empty() {
        return rsx! { Text { tone: TextTone::Muted, "No one has held it yet." } };
    }
    let now = crate::catalogs::now();
    let last = trail.steps.len() - 1;
    rsx! { Steps { label: AccessibleName::try_from(format!("Who has held {}", trail.key)).unwrap_or(name!("Who has held it")), vertical: true,
        for (at, step) in trail.steps.iter().enumerate() {
            Step { key: "{at}",
                state: if at < last { StepState::Complete } else { StepState::Upcoming },
                current: at == last, complete_word: "Held".to_owned(),
                action: match step.conversation {
                    Some(conversation) => StepAction::Button(EventHandler::new(move |()| onopen.call(conversation))),
                    None => StepAction::None,
                },
                hint: rsx! { {step_hint(step, now)} },
                "{party_name(&step.holder, names.as_ref())}"
            }
        }
    } }
}

/// How a holder came to it, when, for how long and with what note.
fn step_hint(step: &TrailStep, now: u64) -> String {
    let held = match step.held_for {
        Some(seconds) => format!("held {}", super::duration(seconds)),
        None => format!(
            "holding it for {}",
            super::duration(now.saturating_sub(step.since))
        ),
    };
    let mut hint = format!("{}, {held}", capitalized(step.how.label()));
    if let Some(note) = &step.note {
        hint.push_str(&format!(": {note}"));
    }
    hint
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn requester_name(requester: &Requester, agents: Option<&Agents>) -> String {
    match requester {
        Requester::User => "You".to_owned(),
        Requester::Agent(id) => party_name(&Party::Agent(id.clone()), agents),
        Requester::Trigger(_) => "A trigger".to_owned(),
    }
}

fn actor_name(actor: &Actor, agents: Option<&Agents>) -> String {
    match actor {
        Actor::User => "You".to_owned(),
        Actor::Agent(id) => party_name(&Party::Agent(id.clone()), agents),
        Actor::Gateway => "The gateway".to_owned(),
    }
}

fn link_kind(link: &Link) -> &'static str {
    match link {
        Link::WorkItem(_) => "Work item",
        Link::PullRequest(_) => "Pull request",
        Link::Commit(_) => "Commit",
        Link::Url(_) => "Link",
    }
}

/// Whether a ticket of `kind` with `unchecked` criteria left must wait for
/// them before it is Done: a task must; a goal is done when its owner says.
fn blocks_done(kind: TicketKind, unchecked: usize) -> bool {
    kind == TicketKind::Task && unchecked > 0
}

/// One history entry in words.
fn describe(entry: &TicketEntry, agents: Option<&Agents>) -> String {
    match &entry.event {
        TicketEvent::Opened => "Opened".to_owned(),
        TicketEvent::Edited { fields } => {
            let fields = fields
                .iter()
                .map(|field| format!("{field:?}").to_lowercase())
                .collect::<Vec<_>>()
                .join(", ");
            format!("Changed its {fields}")
        }
        TicketEvent::Status { to, reason, .. } => match reason {
            Some(reason) => format!("{}: {reason}", to.label()),
            None => format!("Moved to {}", to.label()),
        },
        TicketEvent::Held { to, how, note } => {
            let line = format!("{} to {}", capitalized(how.label()), party_mid(to, agents));
            match note {
                Some(note) => format!("{line}: {note}"),
                None => line,
            }
        }
        TicketEvent::Owner { to, .. } => format!("Now owned by {}", party_mid(to, agents)),
        TicketEvent::Comment(text) => format!("Comment: {text}"),
        TicketEvent::CriterionAdded { text, .. } => format!("Added a criterion: {text}"),
        TicketEvent::CriterionRemoved { text, .. } => format!("Removed a criterion: {text}"),
        TicketEvent::Checked { evidence, .. } => format!("Checked a criterion: {evidence}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::tickets::Arrival;

    #[test]
    fn closed_tickets_only_reopen_and_nothing_moves_to_active() {
        for status in [TicketStatus::Done, TicketStatus::Cancelled] {
            assert_eq!(moves(status).len(), 1);
            assert_eq!(moves(status)[0].0, StatusChange::Reopen);
        }
        for status in TicketStatus::ALL {
            assert!(
                moves(status)
                    .iter()
                    .all(|(to, _)| !matches!(to, StatusChange::Reopen) || !status.is_open())
            );
        }
    }

    #[test]
    fn only_a_task_waits_for_its_criteria() {
        assert!(blocks_done(TicketKind::Task, 1));
        assert!(!blocks_done(TicketKind::Task, 0));
        assert!(!blocks_done(TicketKind::Goal, 2));
    }

    #[test]
    fn a_step_says_how_it_arrived_and_for_how_long() {
        let step = TrailStep {
            holder: Party::Agent("rae".into()),
            since: 100,
            how: Arrival::HandedOff,
            note: Some("needs signing".into()),
            held_for: Some(7_200),
            conversation: None,
        };
        assert_eq!(
            step_hint(&step, 0),
            "Handed off, held 2 hours: needs signing"
        );
        let current = TrailStep {
            held_for: None,
            note: None,
            ..step
        };
        assert_eq!(
            step_hint(&current, 100 + 120),
            "Handed off, holding it for 2 minutes"
        );
    }
}
