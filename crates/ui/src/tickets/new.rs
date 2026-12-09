//! Opening a ticket in a project: what is wanted, how to tell it is done,
//! and who owns it (TKT-001).
use super::{party_from, party_name, party_value, takes_tickets};
use crate::{Saving, State, agent_files::Toggle, forms::FormDialog};
use a206_core::Command;
use a206_core::tickets::{
    MAX_BRIEF, MAX_CRITERIA, MAX_CRITERION, MAX_TITLE, Party, TicketDraft, TicketKind,
    TicketPriority,
};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// A ticket's acceptance criteria, one a line, blank lines left out.
fn criteria(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Why the fields cannot be sent as they are, if they cannot.
fn problem(title: &str, brief: &str, acceptance: &[String]) -> Option<String> {
    let title = title.trim();
    if title.is_empty() {
        return Some("Give it a title.".to_owned());
    }
    if title.len() > MAX_TITLE {
        return Some(format!("The title is longer than {MAX_TITLE} bytes."));
    }
    if brief.len() > MAX_BRIEF {
        return Some(format!(
            "The brief is longer than {} KiB.",
            MAX_BRIEF / 1024
        ));
    }
    if acceptance.len() > MAX_CRITERIA {
        return Some(format!("A ticket takes at most {MAX_CRITERIA} criteria."));
    }
    if acceptance.iter().any(|line| line.len() > MAX_CRITERION) {
        return Some(format!("A criterion is longer than {MAX_CRITERION} bytes."));
    }
    None
}

#[component]
pub(super) fn NewTicketDialog(project: Uuid, onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let agents = crate::agents::use_agents();
    // Only agents staffed on the project can own its tickets; the default
    // one is offered first.
    let staffed = crate::use_snapshot(move |snapshot| {
        let mut staffed: Vec<(String, bool)> = snapshot
            .staffing
            .iter()
            .filter(|staffing| staffing.project == project)
            .map(|staffing| (staffing.agent.clone(), staffing.default))
            .collect();
        staffed.sort_by_key(|(_, default)| !default);
        staffed
    });
    let mut title = use_signal(String::new);
    let mut brief = use_signal(String::new);
    let mut acceptance = use_signal(String::new);
    let mut kind = use_signal(|| TicketKind::Task);
    let mut priority = use_signal(|| TicketPriority::Normal);
    // None until the user picks: the first staffed agent that takes
    // tickets, else the user.
    let mut owner = use_signal(|| None::<Party>);
    let mut backlog = use_signal(|| false);
    let kind_value = use_memo(move || Some(format!("{:?}", kind())));
    let priority_value = use_memo(move || Some(format!("{:?}", priority())));
    let names = agents.value.read().clone();
    let eligible: Vec<String> = staffed
        .read()
        .iter()
        .filter(|(id, _)| takes_tickets(id, names.as_ref()))
        .map(|(id, _)| id.clone())
        .collect();
    let chosen = owner().unwrap_or_else(|| {
        eligible
            .first()
            .map_or(Party::User, |id| Party::Agent(id.clone()))
    });
    let chosen_value = party_value(&chosen);
    let owner_shown = use_memo(use_reactive!(|chosen_value| Some(chosen_value)));
    let owners: Vec<SelectChoice> = std::iter::once(SelectChoice::new("user", "You"))
        .chain(eligible.iter().map(|id| {
            let party = Party::Agent(id.clone());
            SelectChoice::new(party_value(&party), party_name(&party, names.as_ref()))
        }))
        .collect();
    let wanted = criteria(&acceptance.read());
    let problem = problem(&title.read(), &brief.read(), &wanted);
    rsx! { FormDialog { title: "New ticket",
        description: "Assign a piece of this project's work to an agent, or to yourself. The owner holds it until it hands it on.".to_string(),
        submit: "Open ticket", ready: problem.is_none(),
        onclose: move |_| onclose.call(()),
        onsubmit: move |saving: Saving| {
            let draft = TicketDraft {
                project,
                kind: kind(),
                title: title.peek().trim().to_owned(),
                brief: brief.peek().clone(),
                acceptance: criteria(&acceptance.peek()),
                priority: priority(),
                owner: chosen.clone(),
                parent: None,
                depends_on: Default::default(),
                links: Vec::new(),
                backlog: backlog(),
            };
            crate::submit(state, Command::OpenTicket { draft }, saving);
        },
        Field { label: rsx! { "Title" },
            Input { value: ReadSignal::from(title), oninput: move |value| title.set(value), placeholder: "What is to be done" } }
        Field { label: rsx! { "Brief" }, hint: rsx! { "What is wanted and why. Markdown." },
            Textarea { value: ReadSignal::from(brief), oninput: move |value| brief.set(value), rows: "4" } }
        Field { label: rsx! { "Acceptance criteria" }, hint: rsx! { "One a line. A task is done only when each is checked with its evidence." },
            Textarea { value: ReadSignal::from(acceptance), oninput: move |value| acceptance.set(value), rows: "3" } }
        Cluster {
            Field { label: rsx! { "Owner" },
                Select { label: name!("Ticket owner"), value: ReadSignal::from(owner_shown), options: owners,
                    onchange: move |value: String| owner.set(Some(party_from(&value))) } }
            Field { label: rsx! { "Priority" },
                Select { label: name!("Ticket priority"), value: ReadSignal::from(priority_value),
                    options: TicketPriority::ALL.into_iter().map(|p| SelectChoice::new(format!("{p:?}"), p.label())).collect(),
                    onchange: move |value: String| if let Some(p) = TicketPriority::ALL.into_iter().find(|p| format!("{p:?}") == value) { priority.set(p) } } }
            Field { label: rsx! { "Kind" },
                Select { label: name!("Ticket kind"), value: ReadSignal::from(kind_value),
                    options: vec![SelectChoice::new("Task", "Task"), SelectChoice::new("Goal", "Goal")],
                    onchange: move |value: String| kind.set(if value == "Goal" { TicketKind::Goal } else { TicketKind::Task }) } }
        }
        Toggle { label: rsx! { "Keep it in the backlog for now" }, selected: backlog(), onchange: move |keep: bool| backlog.set(keep) }
        if let Some(problem) = problem {
            if !title.read().is_empty() { Text { tone: TextTone::Muted, "{problem}" } }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn criteria_are_the_lines_that_say_something() {
        assert_eq!(
            criteria("  Tests pass \n\n Docs updated\n"),
            vec!["Tests pass".to_owned(), "Docs updated".to_owned()]
        );
    }

    #[test]
    fn a_ticket_needs_a_title_within_the_gateway_limit() {
        assert!(problem("  ", "", &[]).is_some());
        assert!(problem(&"x".repeat(MAX_TITLE + 1), "", &[]).is_some());
        assert!(problem("Tag the release", "", &[]).is_none());
        let long = vec!["y".repeat(MAX_CRITERION + 1)];
        assert!(problem("Tag", "", &long).is_some());
    }
}
