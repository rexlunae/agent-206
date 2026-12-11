//! The form that adds a trigger: for which agent on which project, what
//! makes it fire, and what it does then.
use super::{
    NOWHERE, delivery_choices,
    form::{ArgField, RepeatFields, When},
    trigger_args,
};
use crate::{State, agent_files::Toggle};
use a206_core::{
    Command, PluginSummary, Snapshot,
    extension::TriggerSpec,
    messengers::post_destinations,
    tickets::{TicketKind, TicketPriority},
    triggers::{TicketChangeKind, TicketTemplate, TriggerAction, TriggerDraft, TriggerSource},
};
use fc_dioxus::prelude::*;
use std::collections::BTreeMap;
use uuid::Uuid;

/// What makes the form's trigger fire.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Fires {
    Clock,
    Heartbeat,
    Check {
        extension: String,
        spec: TriggerSpec,
    },
    TicketChange,
}
impl Fires {
    /// The choice's value in the "Fires" field.
    fn key(&self) -> String {
        match self {
            Self::Clock => "clock".into(),
            Self::Heartbeat => "heartbeat".into(),
            // Extension ids hold no `/`.
            Self::Check { extension, spec } => format!("check/{extension}/{}", spec.name),
            Self::TicketChange => "ticket".into(),
        }
    }
    fn timed(&self) -> bool {
        !matches!(self, Self::TicketChange)
    }
    fn checks(&self) -> bool {
        matches!(self, Self::Heartbeat | Self::Check { .. })
    }
}

/// What can fire a trigger: a clock, a heartbeat check, each trigger of an
/// enabled extension, or a ticket change.
pub(super) fn fire_choices(plugins: &[PluginSummary]) -> Vec<(Fires, String)> {
    let mut choices = vec![
        (Fires::Clock, "On a schedule".to_owned()),
        (
            Fires::Heartbeat,
            "On a schedule, after reading HEARTBEAT.md".to_owned(),
        ),
    ];
    for plugin in plugins.iter().filter(|p| p.enabled) {
        for spec in &plugin.triggers {
            choices.push((
                Fires::Check {
                    extension: plugin.id.clone(),
                    spec: spec.clone(),
                },
                format!("On a schedule, when {} “{}” fires", plugin.name, spec.name),
            ));
        }
    }
    choices.push((Fires::TicketChange, "When a ticket changes".to_owned()));
    choices
}

/// The ways a ticket changes that the form offers.
const CHANGES: [(TicketChangeKind, &str); 3] = [
    (TicketChangeKind::Opened, "Opened"),
    (TicketChangeKind::Commented, "Commented on"),
    (TicketChangeKind::Closed, "Closed"),
];

/// What the form's trigger does when it fires.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Does {
    OpenTicket,
    Message,
}

/// The form's answers that make a draft, apart from the schedule.
#[derive(Clone, PartialEq)]
pub(super) struct Answers {
    pub(super) name: String,
    pub(super) project: Option<Uuid>,
    pub(super) agent: Option<String>,
    pub(super) fires: Fires,
    pub(super) inputs: BTreeMap<String, String>,
    pub(super) changes: Vec<TicketChangeKind>,
    pub(super) does: Does,
    pub(super) title: String,
    pub(super) brief: String,
    pub(super) priority: TicketPriority,
    pub(super) coalesce: bool,
    pub(super) conversation: Option<Uuid>,
    pub(super) text: String,
    pub(super) deliver_to: Option<String>,
}

/// Why the form's answers do not make a trigger yet.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(super) enum Incomplete {
    #[error("Give it a name.")]
    Name,
    #[error("Choose a project and an agent staffed on it.")]
    Target,
    #[error("{0}")]
    Schedule(String),
    #[error("{0}")]
    Argument(String),
    #[error("Choose at least one ticket change.")]
    Changes,
    #[error("Give the ticket a title.")]
    Title,
    #[error("Choose one of the agent's conversations.")]
    Conversation,
    #[error("Write the message.")]
    Text,
}

/// The draft the form's answers make with `schedule`, or what is missing.
pub(super) fn draft(
    answers: Answers,
    schedule: Option<Result<a206_core::Schedule, a206_core::ScheduleInputError>>,
) -> Result<TriggerDraft, Incomplete> {
    let name = answers.name.trim().to_owned();
    if name.is_empty() {
        return Err(Incomplete::Name);
    }
    let (Some(project), Some(agent)) = (answers.project, answers.agent) else {
        return Err(Incomplete::Target);
    };
    let schedule = match schedule {
        None => Err(Incomplete::Schedule("Say when it fires.".to_owned())),
        Some(Err(error)) => Err(Incomplete::Schedule(error.to_string())),
        Some(Ok(schedule)) => Ok(schedule),
    };
    let schedule = || schedule.clone();
    let checks = answers.fires.checks();
    let source = match answers.fires {
        Fires::Clock => TriggerSource::Clock {
            schedule: schedule()?,
        },
        Fires::Heartbeat => TriggerSource::Heartbeat {
            schedule: schedule()?,
        },
        Fires::Check { extension, spec } => TriggerSource::ExtensionCheck {
            schedule: schedule()?,
            args: trigger_args(&spec.params, &answers.inputs)
                .map_err(|error| Incomplete::Argument(error.to_string()))?,
            extension,
            check: spec.name,
        },
        Fires::TicketChange if answers.changes.is_empty() => return Err(Incomplete::Changes),
        Fires::TicketChange => TriggerSource::TicketEvent {
            on: answers.changes.into_iter().collect(),
            filter: Default::default(),
        },
    };
    let action = match answers.does {
        Does::OpenTicket if answers.title.trim().is_empty() => return Err(Incomplete::Title),
        Does::OpenTicket => TriggerAction::OpenTicket {
            template: TicketTemplate {
                kind: TicketKind::Task,
                title: answers.title.trim().to_owned(),
                brief: answers.brief,
                acceptance: vec![],
                priority: answers.priority,
                parent: None,
                links: vec![],
            },
            coalesce: answers.coalesce,
        },
        Does::Message => {
            let conversation = answers.conversation.ok_or(Incomplete::Conversation)?;
            // A check sends what it reports, so its own text may be left out.
            if !checks && answers.text.trim().is_empty() {
                return Err(Incomplete::Text);
            }
            TriggerAction::SendMessage {
                conversation,
                text: answers.text,
                deliver_to: answers.deliver_to,
            }
        }
    };
    Ok(TriggerDraft {
        name,
        project,
        agent,
        source,
        action,
    })
}

/// The agents staffed on `project`.
fn staffed(snapshot: &Snapshot, project: Option<Uuid>) -> Vec<String> {
    snapshot
        .staffing
        .iter()
        .filter(|s| Some(s.project) == project)
        .map(|s| s.agent.clone())
        .collect()
}

/// `agent`'s conversations on `project`, by title.
fn agent_conversations(
    snapshot: &Snapshot,
    project: Option<Uuid>,
    agent: Option<&str>,
) -> Vec<SelectChoice> {
    snapshot
        .threads
        .iter()
        .filter(|t| {
            t.project.is_some()
                && t.project == project
                && t.agent
                    .as_ref()
                    .is_some_and(|own| Some(own.id.as_str()) == agent && !own.deleted)
        })
        .map(|t| SelectChoice::new(t.id.to_string(), t.title.clone()))
        .collect()
}

/// `conversation`, if it is still one of the `offered` choices: a choice
/// made for another project or agent is no choice for this one.
pub(super) fn still_offered(conversation: Option<Uuid>, offered: &[SelectChoice]) -> Option<Uuid> {
    conversation.filter(|id| {
        let id = id.to_string();
        offered.iter().any(|choice| choice.value == id)
    })
}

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
        let conv = (convs.len() == 1)
            .then(|| convs[0].value.parse::<Uuid>().ok())
            .flatten();
        (proj, ag, conv)
    };
    let mut project = use_signal(|| default_project);
    let mut agent = use_signal(|| default_agent);
    let fires = use_signal(|| Fires::Clock);
    let inputs = use_signal(BTreeMap::<String, String>::new);
    let changes = use_signal(|| vec![TicketChangeKind::Opened]);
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
    let answers = Answers {
        name: name(),
        project: project(),
        agent: agent(),
        fires: fires(),
        inputs: inputs(),
        changes: changes(),
        does: does(),
        title: title(),
        brief: brief(),
        priority: priority(),
        coalesce: coalesce(),
        conversation: still_offered(conversation(), &offered.read()),
        text: text(),
        deliver_to: deliver_to(),
    };
    let timed = fires().timed();
    let made = draft(answers, if timed { when.schedule() } else { None });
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
    changes: Signal<Vec<TicketChangeKind>>,
) -> Element {
    let (mut fires, mut inputs) = (fires, inputs);
    let choices = crate::use_snapshot(|snapshot| fire_choices(&snapshot.plugins));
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
                    Cluster { for (kind, label) in CHANGES { ChangeChoice { key: "{label}", kind, label, changes } } }
                }
            },
            Fires::Clock => rsx! {},
        }
    }
}

#[component]
fn ChangeChoice(
    kind: TicketChangeKind,
    label: &'static str,
    changes: Signal<Vec<TicketChangeKind>>,
) -> Element {
    let mut changes = changes;
    let checked = use_memo(move || CheckState::from(changes.read().contains(&kind)));
    rsx! { Checkbox { label: rsx! { "{label}" }, checked: ReadSignal::from(checked), onchange: move |on| {
        let mut chosen = changes.write();
        chosen.retain(|value| *value != kind);
        if on { chosen.push(kind); }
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
            agent_conversations(&snapshot, project, agent.as_deref()),
            post_destinations(&snapshot.settings.messengers),
        )
    };
    rsx! {
        Field { label: rsx! { "Then" }, Select { label: name!("What the trigger does"), value: ReadSignal::from(shown),
            options: vec![SelectChoice::new("ticket", "Open a ticket for the agent"), SelectChoice::new("message", "Message one of its conversations")],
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
