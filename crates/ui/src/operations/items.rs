//! A project's assigned work: lanes by status, starting assigned items and
//! a form to add one.
use super::{Agents, parse_named, protocol_error, save};
use crate::{State, call, error::ErrorNotice, route::Route};
use a206_core::{
    AgentProfiles, AgentTeams, Capability, Command, ErrorKind, ErrorReport, Goal, Reply, RunState,
    Thread, WorkAssignee, WorkItem, WorkItemDraft, WorkPriority, WorkStatus,
};
use fc_dioxus::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Items being started, and why the latest start of each failed.
#[derive(Clone, Copy, PartialEq)]
struct Starts {
    starting: Signal<BTreeSet<Uuid>>,
    failures: Signal<BTreeMap<Uuid, ErrorReport>>,
}
impl Starts {
    /// Start `id`'s assigned work unless it is already starting.
    fn start(mut self, state: State, id: Uuid) {
        if !self.starting.write().insert(id) {
            return;
        }
        self.failures.write().remove(&id);
        spawn(async move {
            let result = call(Command::StartWorkItem { item: id }).await;
            self.starting.write().remove(&id);
            let failure = match result {
                Ok(Reply::Thread(thread)) if thread.state == RunState::Failed => {
                    Some(thread.error.unwrap_or_else(|| {
                        protocol_error("assigned work run failed without an error report")
                    }))
                }
                Ok(Reply::Thread(thread)) if thread.state == RunState::Cancelled => {
                    Some(protocol_error("assigned work run was cancelled"))
                }
                Ok(Reply::Thread(_)) => None,
                Ok(_) => Some(protocol_error("gateway did not start the work item")),
                Err(report) => Some(report),
            };
            match failure {
                Some(report) => {
                    self.failures.write().insert(id, report);
                }
                None => {
                    self.failures.write().remove(&id);
                }
            }
            crate::refresh(state).await;
        });
    }
}

/// The work of `project` in lanes by status, and a form to add an item. A
/// failure to add one goes to `failure`.
#[component]
pub(super) fn AssignedWork(
    project: Uuid,
    goals: Vec<Goal>,
    items: Vec<WorkItem>,
    roster: Vec<Thread>,
    manager_grants: BTreeSet<Capability>,
    agents: Agents,
    failure: Signal<Option<ErrorReport>>,
) -> Element {
    let state = use_context::<State>();
    let starts = Starts {
        starting: use_signal(BTreeSet::new),
        failures: use_signal(BTreeMap::new),
    };
    let profiles = (agents.profiles)();
    let teams = (agents.teams)();
    rsx! { Card {
        CardHeader {
            CardTitle { "Assigned work" }
            CardSubtitle { "Each item can be assigned to an agent profile or team. Starting it creates a child conversation beneath the project coordinator and sends the task brief." }
        }
        CardBody {
            GridAuto {
                for status in WorkStatus::ALL {
                    { let lane_items: Vec<_> = items.iter().filter(|item| item.status == status).cloned().collect();
                      rsx! {
                        Card { key: "{status:?}", variant: CardVariant::Subtle,
                            CardHeader { CardTitle { "{status.label()}" } CardSubtitle { "{lane_items.len()} items" } }
                            CardBody {
                                if lane_items.is_empty() {
                                    Text { tone: TextTone::Muted, "No work in this state." }
                                }
                                for item in lane_items {
                                    WorkItemCard {
                                        key: "{item.id}:{item.revision}",
                                        item: item.clone(),
                                        goals: goals.clone(),
                                        profiles: profiles.clone(),
                                        teams: teams.clone(),
                                        roster: roster.clone(),
                                        starting: (starts.starting)().contains(&item.id),
                                        launch_failure: (starts.failures)()
                                            .get(&item.id)
                                            .cloned()
                                            .or_else(|| work_item_launch_failure(&item)),
                                        on_start: move |id| starts.start(state, id),
                                    }
                                }
                            }
                        }
                      }
                    }
                }
            }
        }
        NewWorkItem { project, goals, items, manager_grants, profiles, teams, failure }
    } }
}

/// The form that adds a work item, with its own card body and footer.
#[component]
fn NewWorkItem(
    project: Uuid,
    goals: Vec<Goal>,
    items: Vec<WorkItem>,
    manager_grants: BTreeSet<Capability>,
    profiles: AgentProfiles,
    teams: AgentTeams,
    failure: Signal<Option<ErrorReport>>,
) -> Element {
    let state = use_context::<State>();
    let mut title = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut goal = use_signal(String::new);
    let mut parent = use_signal(String::new);
    let mut assignee = use_signal(String::new);
    let mut priority = use_signal(|| format!("{:?}", WorkPriority::Normal));
    let mut capabilities = use_signal(BTreeSet::<Capability>::new);
    let mut saving = use_signal(|| false);
    rsx! {
        CardBody {
            h3 { "Add work item" }
            if profiles.profiles.is_empty() && teams.teams.is_empty() {
                Text { tone: TextTone::Muted, "You can create unassigned items now. Create agent profiles and teams in Agent modes to delegate work." }
            }
            GridAuto {
                Field {
                    label: rsx! { "Title" },
                    Input { value: ReadSignal::from(title), oninput: move |value| title.set(value), placeholder: "A concrete task" }
                }
                Field {
                    label: rsx! { "Description" },
                    Textarea { value: ReadSignal::from(description), oninput: move |value| description.set(value), rows: "4", placeholder: "Context, constraints, and acceptance criteria" }
                }
                Field {
                    label: rsx! { "Goal" },
                    NativeSelect {
                        value: goal(),
                        onchange: move |value| goal.set(value),
                        option { value: "", "No linked goal" }
                        for goal in &goals {
                            option { value: "{goal.id}", "{goal.title}" }
                        }
                    }
                }
                Field {
                    label: rsx! { "Parent work item" },
                    NativeSelect {
                        value: parent(),
                        onchange: move |value| parent.set(value),
                        option { value: "", "No parent" }
                        for item in &items {
                            option { value: "{item.id}", "{item.title}" }
                        }
                    }
                }
                Field {
                    label: rsx! { "Priority" },
                    NativeSelect {
                        value: priority(),
                        onchange: move |value| priority.set(value),
                        for priority in WorkPriority::ALL {
                            option { value: "{priority:?}", "{priority.label()}" }
                        }
                    }
                }
                Field {
                    label: rsx! { "Assignee" },
                    NativeSelect {
                        value: assignee(),
                        onchange: move |value: String| {
                            assignee.set(value.clone());
                            if value.is_empty() { capabilities.set(BTreeSet::new()); }
                        },
                        option { value: "", "Unassigned" }
                        optgroup { label: "Agent profiles",
                            for profile in &profiles.profiles {
                                option { value: "profile:{profile.id}", "{profile.name}" }
                            }
                        }
                        optgroup { label: "Teams",
                            for team in &teams.teams {
                                option { value: "team:{team.id}", "{team.name}" }
                            }
                        }
                    }
                }
            }
            if !manager_grants.is_empty() && !assignee().is_empty() {
                Field {
                    label: rsx! { "Capabilities requested for this task" },
                    hint: rsx! { "The gateway intersects these with the coordinator's current grants, the agent profile, and the selected mode. Tool calls still follow the normal approval policy." },
                    GridAuto {
                        for capability in manager_grants.iter().copied() {
                            {
                                let selected = capabilities().contains(&capability);
                                rsx! {
                                    WorkCapabilityToggle {
                                        key: "{capability:?}:{selected}",
                                        capability,
                                        selected,
                                        onchange: move |enabled| {
                                            let mut selected = capabilities();
                                            if enabled { selected.insert(capability); } else { selected.remove(&capability); }
                                            capabilities.set(selected);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        CardFooter {
            Button {
                variant: ButtonVariant::Primary,
                availability: if saving() || title().trim().is_empty() { Availability::Disabled } else { Availability::Enabled },
                onclick: move |_| {
                    let Some(chosen_priority) = parse_named(WorkPriority::ALL, &priority()) else { return; };
                    let draft = WorkItemDraft {
                        id: None,
                        project,
                        parent: Uuid::parse_str(&parent()).ok(),
                        goal: Uuid::parse_str(&goal()).ok(),
                        title: title(),
                        description: description(),
                        status: WorkStatus::Todo,
                        priority: chosen_priority,
                        assignee: parse_assignee(&assignee()),
                        requested_capabilities: capabilities(),
                        blocked_reason: None,
                    };
                    saving.set(true);
                    spawn(async move {
                        let saved = save(
                            Command::SaveWorkItem { draft, expected_revision: None },
                            |reply| matches!(reply, Reply::WorkItem(_)),
                            "gateway did not save the work item",
                        )
                        .await;
                        match saved {
                            Ok(()) => {
                                title.set(String::new());
                                description.set(String::new());
                                goal.set(String::new());
                                parent.set(String::new());
                                assignee.set(String::new());
                                priority.set(format!("{:?}", WorkPriority::Normal));
                                capabilities.set(BTreeSet::new());
                                failure.set(None);
                            }
                            Err(report) => failure.set(Some(report)),
                        }
                        saving.set(false);
                        crate::refresh(state).await;
                    });
                },
                Icon { name: IconName::Plus, size: IconSize::Sm } "Add work item"
            }
        }
    }
}

/// One work item: its status, blocker, assigned conversation and start.
#[component]
fn WorkItemCard(
    item: WorkItem,
    goals: Vec<Goal>,
    profiles: AgentProfiles,
    teams: AgentTeams,
    roster: Vec<Thread>,
    starting: bool,
    launch_failure: Option<ErrorReport>,
    on_start: EventHandler<Uuid>,
) -> Element {
    let state = use_context::<State>();
    let mut status = use_signal(|| format!("{:?}", item.status));
    let mut blocker = use_signal(|| item.blocked_reason.clone().unwrap_or_default());
    let mut failure = use_signal(|| None::<ErrorReport>);
    let goal = item
        .goal
        .and_then(|id| goals.iter().find(|goal| goal.id == id))
        .cloned();
    let assignee = assignee_label(item.assignee.as_ref(), &profiles, &teams);
    let linked_thread = item
        .thread
        .and_then(|id| roster.iter().find(|thread| thread.id == id));
    let update_item = item.clone();

    rsx! {
        Card { variant: CardVariant::Elevated,
            CardHeader {
                CardTitle { "{item.title}" }
                CardSubtitle { "{item.priority.label()} priority · {assignee}" }
            }
            CardBody {
                if !item.description.is_empty() { p { "{item.description}" } }
                if let Some(goal) = &goal { Badge { tone: BadgeTone::Info, "Goal: {goal.title}" } }
                if let Some(reason) = &item.blocked_reason { Text { tone: TextTone::Muted, "Blocker: {reason}" } }
                GridAuto {
                    Field {
                        label: rsx! { "Status" },
                        NativeSelect {
                            value: status(),
                            onchange: move |value| status.set(value),
                            for candidate in WorkStatus::ALL {
                                option { value: "{candidate:?}", "{candidate.label()}" }
                            }
                        }
                    }
                    if status() == "Blocked" {
                        Field {
                            label: rsx! { "Blocker reason" },
                            Input { value: ReadSignal::from(blocker), oninput: move |value| blocker.set(value), placeholder: "What is blocked, and what is needed?" }
                        }
                    }
                }
                if let Some(report) = failure() { ErrorNotice { report, title: "Work item was not updated".to_string() } }
                if let Some(report) = launch_failure { ErrorNotice { report, title: "Assigned work could not start".to_string() } }
                if let Some(thread) = linked_thread {
                    Stack {
                        Text { tone: TextTone::Muted, "Assigned conversation: {thread.state:?}" }
                        LinkButton {
                            variant: ButtonVariant::Secondary,
                            href: Route::Chat { id: thread.id, split: None, message: None }.to_string(),
                            Icon { name: IconName::Sparkles, size: IconSize::Sm } "Open agent conversation"
                        }
                    }
                    if let Some(reply) = thread.messages.iter().rev().find(|message| message.role == a206_core::Role::Assistant) {
                        Disclosure { summary: rsx! { "Latest agent response" }, p { "{reply.text}" } }
                    }
                }
                if item.assignee.is_some() && !matches!(item.status, WorkStatus::Done | WorkStatus::Cancelled)
                    && !item.brief_admitted {
                    Button {
                        variant: ButtonVariant::Primary,
                        busy: starting,
                        onclick: move |_| {
                            on_start.call(item.id);
                        },
                        Icon { name: IconName::Play, size: IconSize::Sm } "Start assigned work"
                    }
                } else if item.assignee.is_none() {
                    Text { tone: TextTone::Muted, "Assign a profile or team before starting this item." }
                }
                Button {
                    variant: ButtonVariant::Secondary,
                    onclick: move |_| {
                        let Some(status) = parse_named(WorkStatus::ALL, &status()) else { return; };
                        let item = update_item.clone();
                        let draft = WorkItemDraft {
                            id: Some(item.id),
                            project: item.project,
                            parent: item.parent,
                            goal: item.goal,
                            title: item.title.clone(),
                            description: item.description.clone(),
                            status,
                            priority: item.priority,
                            assignee: item.assignee.clone(),
                            requested_capabilities: item.requested_capabilities.clone(),
                            blocked_reason: Some(blocker()),
                        };
                        let expected_revision = item.revision;
                        spawn(async move {
                            let saved = save(
                                Command::SaveWorkItem { draft, expected_revision: Some(expected_revision) },
                                |reply| matches!(reply, Reply::WorkItem(_)),
                                "gateway did not update the work item",
                            )
                            .await;
                            failure.set(saved.err());
                            crate::refresh(state).await;
                        });
                    },
                    "Save status"
                }
            }
        }
    }
}

#[component]
fn WorkCapabilityToggle(
    capability: Capability,
    selected: bool,
    onchange: EventHandler<bool>,
) -> Element {
    let mut checked = use_signal(|| selected);
    let checked_state = use_memo(move || {
        if checked() {
            CheckState::On
        } else {
            CheckState::Off
        }
    });
    rsx! {
        Checkbox {
            label: rsx! { "{capability.label()}" },
            checked: ReadSignal::from(checked_state),
            onchange: move |enabled| {
                checked.set(enabled);
                onchange.call(enabled);
            }
        }
    }
}

fn assignee_label(
    assignee: Option<&WorkAssignee>,
    profiles: &AgentProfiles,
    teams: &AgentTeams,
) -> String {
    match assignee {
        Some(WorkAssignee::Profile(id)) => profiles
            .get(id)
            .map(|profile| profile.name.clone())
            .unwrap_or_else(|| format!("{id} · unavailable")),
        Some(WorkAssignee::Team(id)) => teams
            .get(id)
            .map(|team| team.name.clone())
            .unwrap_or_else(|| format!("{id} · unavailable")),
        None => "Unassigned".to_owned(),
    }
}

fn parse_assignee(value: &str) -> Option<WorkAssignee> {
    let (kind, id) = value.split_once(':')?;
    if id.is_empty() {
        return None;
    }
    match kind {
        "profile" => Some(WorkAssignee::Profile(id.to_owned())),
        "team" => Some(WorkAssignee::Team(id.to_owned())),
        _ => None,
    }
}

fn work_item_launch_failure(item: &WorkItem) -> Option<ErrorReport> {
    match item.run_state {
        Some(RunState::Failed) => {
            Some(item.run_error.clone().unwrap_or_else(|| {
                protocol_error("assigned work run failed without an error report")
            }))
        }
        Some(RunState::Cancelled) => Some(item.run_error.clone().unwrap_or_else(|| {
            ErrorReport::new(ErrorKind::Cancelled, "assigned work run was cancelled")
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{RunState, WorkPriority};

    #[test]
    fn assigned_run_failure_is_reconstructed_from_the_saved_work_item() {
        let report = ErrorReport::new(ErrorKind::Provider, "provider unavailable");
        let item = WorkItem {
            id: Uuid::new_v4(),
            project: Uuid::new_v4(),
            parent: None,
            goal: None,
            title: "Assigned task".into(),
            description: String::new(),
            status: WorkStatus::InProgress,
            priority: WorkPriority::Normal,
            assignee: Some(WorkAssignee::Profile("writer".into())),
            requested_capabilities: BTreeSet::new(),
            blocked_reason: None,
            thread: Some(Uuid::new_v4()),
            brief_admitted: true,
            run_state: Some(RunState::Failed),
            run_error: Some(report.clone()),
            revision: 1,
        };

        assert_eq!(work_item_launch_failure(&item), Some(report));
    }
}
