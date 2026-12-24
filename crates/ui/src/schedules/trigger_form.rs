//! The form that adds a trigger: for which agent on which project, what
//! makes it fire, and what it does then.
use super::{
    NOWHERE, delivery_choices,
    form::{ArgField, RepeatFields, When},
};
use crate::{State, agent_files::Toggle};
use a206_core::{
    Command,
    messengers::post_destinations,
    scheduled::form::{
        Answers, Does, Fires, agent_conversations, fire_choices, staffed, still_offered,
        ticket_changes,
    },
    tickets::TicketPriority,
    triggers::{TicketChangeKind, TicketTemplate},
};
use fc_dioxus::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The form that adds a trigger, in a dialog. It closes once the gateway
/// accepted it; a refusal stays inside it.
#[component]
pub(super) fn AddTrigger(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let mut name = use_signal(String::new);
    let (default_project, default_agent, default_conversation) = {
        let data = state.data.peek();
        let proj = (data.projects.len() == 1).then(|| data.projects[0].id);
        let agents_for_proj = staffed(&data, proj);
        let ag = (agents_for_proj.len() == 1).then(|| agents_for_proj[0].clone());
        let convs = agent_conversations(&data, proj, ag.as_deref());
        let conv = (convs.len() == 1).then(|| convs[0].0);
        (proj, ag, conv)
    };
    let mut project = use_signal(|| default_project);
    let mut agent = use_signal(|| default_agent);
    let fires = use_signal(|| Fires::Clock);
    let inputs = use_signal(BTreeMap::<String, String>::new);
    let changes = use_signal(|| Answers::default().changes);
    let does = use_signal(|| Does::OpenTicket);
    let title = use_signal(String::new);
    let brief = use_signal(String::new);
    let priority = use_signal(|| TicketPriority::Normal);
    let coalesce = use_signal(|| true);
    let mut conversation = use_signal(|| default_conversation);
    let text = use_signal(String::new);
    let deliver_to = use_signal(|| None::<String>);
    let when = When::use_when();
    let projects = crate::use_snapshot(|snapshot| {
        snapshot
            .projects
            .iter()
            .map(|p| SelectChoice::new(p.id.to_string(), p.name.clone()))
            .collect::<Vec<_>>()
    });
    let agents = use_memo(move || staffed(&state.data.read(), project()));
    let offered =
        use_memo(move || agent_conversations(&state.data.read(), project(), agent().as_deref()));
    let project_shown = use_memo(move || project().map(|p| p.to_string()));
    let agent_shown = use_memo(move || agent.cloned());
    let blank = Answers::default();
    let answers = Answers {
        name: name(),
        project: project(),
        agent: agent(),
        fires: fires(),
        inputs: inputs(),
        changes: changes(),
        does: does(),
        template: TicketTemplate {
            title: title(),
            brief: brief(),
            priority: priority(),
            ..blank.template
        },
        coalesce: coalesce(),
        conversation: still_offered(conversation(), &offered.read()),
        text: text(),
        deliver_to: deliver_to(),
        ..blank
    };
    let timed = fires().timed();
    let made = answers.draft(when.schedule().as_ref());
    let invalid = match when.schedule() {
        Some(Err(error)) => Some(error.to_string()),
        _ => None,
    };
    let missing = made.as_ref().err().map(ToString::to_string);
    rsx! { crate::forms::FormDialog { title: "Add a trigger", submit: "Add", size: DialogSize::Lg, onclose, ready: made.is_ok(),
        description: "The gateway checks the agent, the schedule and what the trigger does when you add it, and checks the agent's staffing again at every firing.",
        onsubmit: move |saving| {
            let Ok(draft) = made.clone() else { return };
            crate::submit(state, Command::AddTrigger { draft }, saving);
        },
        GridAuto {
            Field { label: rsx! { "Name" }, Input { value: ReadSignal::from(name), oninput: move |v| name.set(v), placeholder: "Nightly triage" } }
            Field { label: rsx! { "Project" }, Select { label: name!("Project the trigger acts on"), value: ReadSignal::from(project_shown), placeholder: "Choose a project", options: projects(),
                onchange: move |id: String| { project.set(id.parse().ok()); agent.set(None); conversation.set(None); } } }
            Field { label: rsx! { "Agent" }, hint: rsx! { "Agents staffed on the project, from Agents." },
                Select { label: name!("Agent the trigger acts for"), value: ReadSignal::from(agent_shown), placeholder: "Choose an agent",
                    options: agents().into_iter().map(|a| SelectChoice::new(a.clone(), a)).collect(),
                    onchange: move |id: String| { agent.set(Some(id)); conversation.set(None); } } }
            FireFields { fires, inputs, changes }
            if timed { RepeatFields { when, invalid } }
            DoFields { does, title, brief, priority, coalesce, conversation, text, deliver_to, project: project(), agent: agent(), checks: fires().checks() }
        }
        if let Some(missing) = missing { Text { tone: TextTone::Muted, role: "status", "{missing}" } }
    } }
}

/// What makes the trigger fire, with the arguments or ticket changes it
/// needs.
#[component]
fn FireFields(
    fires: Signal<Fires>,
    inputs: Signal<BTreeMap<String, String>>,
    changes: Signal<BTreeSet<TicketChangeKind>>,
) -> Element {
    let (mut fires, mut inputs) = (fires, inputs);
    let choices = crate::use_snapshot(|snapshot| fire_choices(&snapshot.plugins, &Fires::Clock));
    let selected = use_memo(move || Some(fires().key()));
    rsx! {
        Field { label: rsx! { "Fires" }, hint: rsx! { "Checks come from enabled extensions." },
            Select { label: name!("What makes the trigger fire"), value: ReadSignal::from(selected),
                options: choices().iter().map(|(choice, label)| SelectChoice::new(choice.key(), label.clone())).collect(),
                onchange: move |key: String| if let Some((choice, _)) = choices().into_iter().find(|(c, _)| c.key() == key) {
                    fires.set(choice);
                    inputs.set(Default::default());
                }
            } }
        match fires() {
            Fires::Heartbeat => rsx! {
                Text { tone: TextTone::Muted, "Each firing reads HEARTBEAT.md at the project root, if the agent may read the project. An empty checklist does nothing." }
            },
            Fires::Check { spec, .. } => rsx! {
                Text { tone: TextTone::Muted, "{spec.description} Each check runs with the agent's staffing at the time; the extension also needs the permissions the check uses. A check that finds nothing does nothing." }
                for param in spec.params.clone() {
                    ArgField { key: "{param.name}", param: param.clone(), value: inputs().get(&param.name).cloned().unwrap_or_default(),
                        oninput: move |v: String| { inputs.write().insert(param.name.clone(), v); }
                    }
                }
            },
            Fires::TicketChange => rsx! {
                fieldset { legend { "When a ticket of the project is" }
                    Cluster { for (kind, label) in ticket_changes() { ChangeChoice { key: "{label}", kind, label, changes } } }
                }
            },
            Fires::Clock => rsx! {},
        }
    }
}

#[component]
fn ChangeChoice(
    kind: TicketChangeKind,
    label: String,
    changes: Signal<BTreeSet<TicketChangeKind>>,
) -> Element {
    let mut changes = changes;
    let checked = use_memo(move || CheckState::from(changes.read().contains(&kind)));
    rsx! { Checkbox { label: rsx! { "{label}" }, checked: ReadSignal::from(checked), onchange: move |on| {
        let mut chosen = changes.write();
        if on { chosen.insert(kind); } else { chosen.remove(&kind); }
    } } }
}

/// What the trigger does: open a ticket for the agent, or message one of its
/// conversations on the project.
#[component]
#[allow(clippy::too_many_arguments)]
fn DoFields(
    does: Signal<Does>,
    title: Signal<String>,
    brief: Signal<String>,
    priority: Signal<TicketPriority>,
    coalesce: Signal<bool>,
    conversation: Signal<Option<Uuid>>,
    text: Signal<String>,
    deliver_to: Signal<Option<String>>,
    project: Option<Uuid>,
    agent: Option<String>,
    checks: bool,
) -> Element {
    let state = use_context::<State>();
    let (mut does, mut title, mut brief, mut priority, mut coalesce) =
        (does, title, brief, priority, coalesce);
    let (mut conversation, mut text, mut deliver_to) = (conversation, text, deliver_to);
    let shown = use_memo(move || {
        Some(match does() {
            Does::OpenTicket => "ticket".to_owned(),
            Does::Message => "message".to_owned(),
        })
    });
    let priority_shown = use_memo(move || Some(format!("{:?}", priority())));
    let conversation_shown = use_memo(move || conversation().map(|c| c.to_string()));
    let deliver_shown = use_memo(move || Some(deliver_to().unwrap_or_else(|| NOWHERE.to_owned())));
    let (conversations, destinations) = {
        let snapshot = state.data.read();
        (
            agent_conversations(&snapshot, project, agent.as_deref())
                .into_iter()
                .map(|(id, title)| SelectChoice::new(id.to_string(), title))
                .collect::<Vec<_>>(),
            post_destinations(&snapshot.settings.messengers),
        )
    };
    rsx! {
        Field { label: rsx! { "Then" }, Select { label: name!("What the trigger does"), value: ReadSignal::from(shown),
            options: vec![SelectChoice::new("ticket", Does::OpenTicket.label()), SelectChoice::new("message", Does::Message.label())],
            onchange: move |value: String| does.set(if value == "message" { Does::Message } else { Does::OpenTicket })
        } }
        match does() {
            Does::OpenTicket => rsx! {
                Field { label: rsx! { "Ticket title" }, Input { value: ReadSignal::from(title), oninput: move |v| title.set(v) } }
                Field { label: rsx! { "Brief" }, hint: rsx! { "What the firing reports is added after it." }, Textarea { value: ReadSignal::from(brief), oninput: move |v| brief.set(v), rows: "3" } }
                Field { label: rsx! { "Priority" }, Select { label: name!("Ticket priority"), value: ReadSignal::from(priority_shown),
                    options: TicketPriority::ALL.into_iter().map(|p| SelectChoice::new(format!("{p:?}"), p.label())).collect(),
                    onchange: move |value: String| if let Some(p) = TicketPriority::ALL.into_iter().find(|p| format!("{p:?}") == value) { priority.set(p) } } }
                Toggle { label: rsx! { "While its ticket is open, comment on it instead of opening another" }, selected: coalesce(), onchange: move |on: bool| coalesce.set(on) }
            },
            Does::Message => rsx! {
                Field { label: rsx! { "Conversation" }, hint: rsx! { "The agent's conversations on the project." },
                    Select { label: name!("Conversation the trigger messages"), value: ReadSignal::from(conversation_shown), placeholder: "Choose a conversation", options: conversations,
                        onchange: move |id: String| conversation.set(id.parse().ok()) } }
                Field { label: rsx! { "Message" }, hint: rsx! { if checks { "Optional; what the check reports follows it." } else { "Sent as if you typed it." } },
                    Textarea { value: ReadSignal::from(text), oninput: move |v| text.set(v), rows: "3" } }
                Field { label: rsx! { "Post replies to" }, hint: rsx! { "A webhook, or an allowed chat of a connected messenger, from Messengers." },
                    Select { label: name!("Messenger the replies are posted to"), value: ReadSignal::from(deliver_shown), options: delivery_choices(&destinations, None),
                        onchange: move |to: String| deliver_to.set(Some(to).filter(|to| to != NOWHERE)) } }
            },
        }
    }
}
