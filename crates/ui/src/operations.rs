use crate::{PageFrame, State, call, error::ErrorNotice, route::Route};
use a206_core::{
    AgentProfiles, AgentTeams, Capability, Command, ErrorKind, ErrorReport, Goal, GoalDraft,
    GoalStatus, Project, Reply, Snapshot, Thread, WorkAssignee, WorkItem, WorkItemDraft,
    WorkPriority, WorkStatus,
};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;

async fn load_agents() -> Result<(AgentProfiles, AgentTeams), ErrorReport> {
    let profiles = match call(Command::AgentProfiles).await? {
        Reply::AgentProfiles(profiles) => profiles,
        _ => {
            return Err(ErrorReport::new(
                ErrorKind::Protocol,
                "gateway did not list agent profiles",
            ));
        }
    };
    let teams = match call(Command::AgentTeams).await? {
        Reply::AgentTeams(teams) => teams,
        _ => {
            return Err(ErrorReport::new(
                ErrorKind::Protocol,
                "gateway did not list agent teams",
            ));
        }
    };
    Ok((profiles, teams))
}

#[component]
pub(crate) fn Work(project: Option<Uuid>) -> Element {
    let state = use_context::<State>();
    let effective = {
        let snapshot = state.data.read();
        project
            .filter(|id| {
                snapshot
                    .projects
                    .iter()
                    .any(|candidate| candidate.id == *id)
            })
            .or_else(|| snapshot.projects.first().map(|candidate| candidate.id))
    };
    rsx! { WorkBoard { key: "{effective:?}", project: effective } }
}

#[component]
fn WorkBoard(project: Option<Uuid>) -> Element {
    let state = use_context::<State>();
    let mut profiles = use_signal(AgentProfiles::default);
    let mut teams = use_signal(AgentTeams::default);
    let mut agent_failure = use_signal(|| None::<ErrorReport>);
    let reload_agents = move || {
        spawn(async move {
            match load_agents().await {
                Ok((listed_profiles, listed_teams)) => {
                    profiles.set(listed_profiles);
                    teams.set(listed_teams);
                    agent_failure.set(None);
                }
                Err(report) => agent_failure.set(Some(report)),
            }
        });
    };
    use_hook(reload_agents);

    let (projects, selected_project, goals, items, manager_grants, roster) = {
        let snapshot = state.data.read();
        let projects = snapshot.projects.clone();
        let selected = project
            .and_then(|id| projects.iter().find(|candidate| candidate.id == id))
            .or_else(|| projects.first())
            .cloned();
        if let Some(selected) = selected {
            let goals = snapshot
                .goals
                .iter()
                .filter(|goal| goal.project == selected.id)
                .cloned()
                .collect();
            let items = snapshot
                .work_items
                .iter()
                .filter(|item| item.project == selected.id)
                .cloned()
                .collect();
            let manager_grants = snapshot
                .threads
                .iter()
                .find(|thread| thread.id == selected.manager)
                .map(|thread| thread.grant.capabilities.clone())
                .unwrap_or_default();
            let roster = project_roster(&snapshot, &selected);
            (
                projects,
                Some(selected),
                goals,
                items,
                manager_grants,
                roster,
            )
        } else {
            (projects, None, vec![], vec![], BTreeSet::new(), vec![])
        }
    };

    let mut goal_title = use_signal(String::new);
    let mut goal_outcome = use_signal(String::new);
    let mut goal_parent = use_signal(String::new);
    let mut task_title = use_signal(String::new);
    let mut task_description = use_signal(String::new);
    let mut task_goal = use_signal(String::new);
    let mut task_parent = use_signal(String::new);
    let mut task_assignee = use_signal(String::new);
    let mut task_priority = use_signal(|| "Normal".to_owned());
    let mut task_capabilities = use_signal(BTreeSet::<Capability>::new);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut saving_goal = use_signal(|| false);
    let mut saving_item = use_signal(|| false);
    let mut starting_items = use_signal(BTreeSet::<Uuid>::new);
    let mut start_failures = use_signal(std::collections::BTreeMap::<Uuid, ErrorReport>::new);
    let start_work = move |id: Uuid| {
        if !starting_items.write().insert(id) {
            return;
        }
        start_failures.write().remove(&id);
        spawn(async move {
            let result = call(Command::StartWorkItem { item: id }).await;
            starting_items.write().remove(&id);
            match result {
                Ok(Reply::Thread(thread)) if thread.state == a206_core::RunState::Failed => {
                    start_failures.write().insert(
                        id,
                        thread.error.unwrap_or_else(|| {
                            protocol_error("assigned work run failed without an error report")
                        }),
                    );
                }
                Ok(Reply::Thread(thread)) if thread.state == a206_core::RunState::Cancelled => {
                    start_failures
                        .write()
                        .insert(id, protocol_error("assigned work run was cancelled"));
                }
                Ok(Reply::Thread(_)) => {
                    start_failures.write().remove(&id);
                }
                Ok(_) => {
                    start_failures
                        .write()
                        .insert(id, protocol_error("gateway did not start the work item"));
                }
                Err(report) => {
                    start_failures.write().insert(id, report);
                }
            }
            crate::refresh(state).await;
        });
    };

    let profile_list = profiles();
    let team_list = teams();
    let (active_goals, active_items) = (
        goals
            .iter()
            .filter(|goal| goal.status == GoalStatus::Active)
            .count(),
        items
            .iter()
            .filter(|item| !matches!(item.status, WorkStatus::Done | WorkStatus::Cancelled))
            .count(),
    );
    let selected_project_id = selected_project.as_ref().map(|project| project.id);

    rsx! {
        PageFrame {
            icon: IconName::Check,
            kicker: "Projects",
            title: "Work board",
            description: "Connect project outcomes to assigned agent work, track blockers, and see the project's delegation tree.",
            if projects.is_empty() {
                EmptyState {
                    title: rsx! { "Create a project to organize work" },
                    body: rsx! { "Goals and assigned work items belong to a project. Create one before setting up its board." },
                    icon: rsx! { Icon { name: IconName::Folder } },
                    actions: rsx! { LinkButton { href: Route::Projects {}.to_string(), variant: ButtonVariant::Primary, "Open projects" } }
                }
            } else if let Some(selected) = selected_project.clone() {
                Field {
                    label: rsx! { "Project" },
                    NativeSelect {
                        value: selected.id.to_string(),
                        onchange: move |value: String| {
                            let selected = Uuid::parse_str(&value).ok();
                            state.navigator.push(Route::Work { project: selected });
                        },
                        for project in &projects {
                            option { value: "{project.id}", "{project.name}" }
                        }
                    }
                }

                if let Some(report) = agent_failure() {
                    ErrorNotice { report, title: "Agent assignments unavailable".to_string(),
                        dismiss: move |_| agent_failure.set(None) }
                    Button { variant: ButtonVariant::Secondary, onclick: move |_| reload_agents(), "Refresh profiles and teams" }
                }
                if let Some(report) = failure() {
                    ErrorNotice { report, title: "Work operation failed".to_string(),
                        dismiss: move |_| failure.set(None) }
                }

                div { class: "fc-grid-auto",
                    Metric {
                        label: name!("Goals"),
                        title: rsx! { "Active goals" },
                        value: Some(active_goals as f64),
                        display: active_goals.to_string(),
                        meta: rsx! { "Project outcomes" }
                    }
                    Metric {
                        label: name!("Work items"),
                        title: rsx! { "Open work" },
                        value: Some(active_items as f64),
                        display: active_items.to_string(),
                        meta: rsx! { "Assigned tasks and blockers" }
                    }
                    Metric {
                        label: name!("Delegated conversations"),
                        title: rsx! { "Project agents" },
                        value: Some(roster.len() as f64),
                        display: roster.len().to_string(),
                        meta: rsx! { "Including the coordinator" }
                    }
                }

                Card {
                    CardHeader {
                        CardTitle { "Goals" }
                        CardSubtitle { "Record project outcomes explicitly. Goal status is changed by a person, not inferred from task completion." }
                    }
                    CardBody {
                        if goals.is_empty() {
                            p { class: "fc-u-text-muted", "No goals for this project yet." }
                        }
                        for goal in &goals {
                            GoalCard { key: "{goal.id}:{goal.revision}", goal: goal.clone(), goals: goals.clone() }
                        }
                    }
                    CardBody {
                        h3 { "Add a goal" }
                        div { class: "fc-grid-auto",
                            Field {
                                label: rsx! { "Goal title" },
                                Input { value: ReadSignal::from(goal_title), oninput: move |value| goal_title.set(value), placeholder: "A measurable outcome" }
                            }
                            Field {
                                label: rsx! { "Outcome" },
                                Textarea { value: ReadSignal::from(goal_outcome), oninput: move |value| goal_outcome.set(value), rows: "3", placeholder: "Describe how the team will know this goal is achieved" }
                            }
                            Field {
                                label: rsx! { "Parent goal (optional)" },
                                NativeSelect {
                                    value: goal_parent(),
                                    onchange: move |value| goal_parent.set(value),
                                    option { value: "", "No parent" }
                                    for goal in &goals {
                                        option { value: "{goal.id}", "{goal.title}" }
                                    }
                                }
                            }
                        }
                    }
                    CardFooter {
                        Button {
                            variant: ButtonVariant::Primary,
                            availability: if saving_goal() || goal_title().trim().is_empty() || goal_outcome().trim().is_empty() { Availability::Disabled } else { Availability::Enabled },
                            onclick: move |_| {
                                let Some(project) = selected_project_id else { return; };
                                let draft = GoalDraft {
                                    id: None,
                                    project,
                                    parent: Uuid::parse_str(&goal_parent()).ok(),
                                    title: goal_title(),
                                    outcome: goal_outcome(),
                                    status: GoalStatus::Active,
                                };
                                saving_goal.set(true);
                                spawn(async move {
                                    match call(Command::SaveGoal { draft, expected_revision: None }).await {
                                        Ok(Reply::Goal(_)) => {
                                            goal_title.set(String::new());
                                            goal_outcome.set(String::new());
                                            goal_parent.set(String::new());
                                            failure.set(None);
                                        }
                                        Ok(_) => failure.set(Some(protocol_error("gateway did not save the goal"))),
                                        Err(report) => failure.set(Some(report)),
                                    }
                                    saving_goal.set(false);
                                    crate::refresh(state).await;
                                });
                            },
                            Icon { name: IconName::Plus, size: IconSize::Sm } "Add goal"
                        }
                    }
                }

                Card {
                    CardHeader {
                        CardTitle { "Assigned work" }
                        CardSubtitle { "Each item can be assigned to an agent profile or team. Starting it creates a child conversation beneath the project coordinator and sends the task brief." }
                    }
                    CardBody {
                        div { class: "fc-grid-auto",
                            for status in WorkStatus::ALL {
                                { let lane_items: Vec<_> = items.iter().filter(|item| item.status == status).cloned().collect();
                                  rsx! {
                                    Card { key: "{status:?}", variant: CardVariant::Subtle,
                                        CardHeader { CardTitle { "{status.label()}" } CardSubtitle { "{lane_items.len()} items" } }
                                        CardBody {
                                            if lane_items.is_empty() {
                                                p { class: "fc-u-text-muted", "No work in this state." }
                                            }
                                            for item in lane_items {
                                                WorkItemCard {
                                                    key: "{item.id}:{item.revision}",
                                                    item: item.clone(),
                                                    goals: goals.clone(),
                                                    profiles: profile_list.clone(),
                                                    teams: team_list.clone(),
                                                    roster: roster.clone(),
                                                    starting: starting_items().contains(&item.id),
                                                    launch_failure: start_failures()
                                                        .get(&item.id)
                                                        .cloned()
                                                        .or_else(|| work_item_launch_failure(&item)),
                                                    on_start: start_work,
                                                }
                                            }
                                        }
                                    }
                                  }
                                }
                            }
                        }
                    }
                    CardBody {
                        h3 { "Add work item" }
                        if profile_list.profiles.is_empty() && team_list.teams.is_empty() {
                            p { class: "fc-u-text-muted", "You can create unassigned items now. Create agent profiles and teams in Agent modes to delegate work." }
                        }
                        div { class: "fc-grid-auto",
                            Field {
                                label: rsx! { "Title" },
                                Input { value: ReadSignal::from(task_title), oninput: move |value| task_title.set(value), placeholder: "A concrete task" }
                            }
                            Field {
                                label: rsx! { "Description" },
                                Textarea { value: ReadSignal::from(task_description), oninput: move |value| task_description.set(value), rows: "4", placeholder: "Context, constraints, and acceptance criteria" }
                            }
                            Field {
                                label: rsx! { "Goal" },
                                NativeSelect {
                                    value: task_goal(),
                                    onchange: move |value| task_goal.set(value),
                                    option { value: "", "No linked goal" }
                                    for goal in &goals {
                                        option { value: "{goal.id}", "{goal.title}" }
                                    }
                                }
                            }
                            Field {
                                label: rsx! { "Parent work item" },
                                NativeSelect {
                                    value: task_parent(),
                                    onchange: move |value| task_parent.set(value),
                                    option { value: "", "No parent" }
                                    for item in &items {
                                        option { value: "{item.id}", "{item.title}" }
                                    }
                                }
                            }
                            Field {
                                label: rsx! { "Priority" },
                                NativeSelect {
                                    value: task_priority(),
                                    onchange: move |value| task_priority.set(value),
                                    for priority in WorkPriority::ALL {
                                        option { value: "{priority:?}", "{priority.label()}" }
                                    }
                                }
                            }
                            Field {
                                label: rsx! { "Assignee" },
                                NativeSelect {
                                    value: task_assignee(),
                                    onchange: move |value: String| {
                                        task_assignee.set(value.clone());
                                        if value.is_empty() { task_capabilities.set(BTreeSet::new()); }
                                    },
                                    option { value: "", "Unassigned" }
                                    optgroup { label: "Agent profiles",
                                        for profile in &profile_list.profiles {
                                            option { value: "profile:{profile.id}", "{profile.name}" }
                                        }
                                    }
                                    optgroup { label: "Teams",
                                        for team in &team_list.teams {
                                            option { value: "team:{team.id}", "{team.name}" }
                                        }
                                    }
                                }
                            }
                        }
                        if !manager_grants.is_empty() && !task_assignee().is_empty() {
                            Field {
                                label: rsx! { "Capabilities requested for this task" },
                                hint: rsx! { "The gateway intersects these with the coordinator's current grants, the agent profile, and the selected mode. Tool calls still follow the normal approval policy." },
                                div { class: "fc-grid-auto",
                                    for capability in manager_grants.iter().copied() {
                                        {
                                            let selected = task_capabilities().contains(&capability);
                                            rsx! {
                                                WorkCapabilityToggle {
                                                    key: "{capability:?}:{selected}",
                                                    capability,
                                                    selected,
                                                    onchange: move |enabled| {
                                                        let mut selected = task_capabilities();
                                                        if enabled { selected.insert(capability); } else { selected.remove(&capability); }
                                                        task_capabilities.set(selected);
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
                            availability: if saving_item() || task_title().trim().is_empty() { Availability::Disabled } else { Availability::Enabled },
                            onclick: move |_| {
                                let Some(project) = selected_project_id else { return; };
                                let Some(priority) = parse_priority(&task_priority()) else { return; };
                                let draft = WorkItemDraft {
                                    id: None,
                                    project,
                                    parent: Uuid::parse_str(&task_parent()).ok(),
                                    goal: Uuid::parse_str(&task_goal()).ok(),
                                    title: task_title(),
                                    description: task_description(),
                                    status: WorkStatus::Todo,
                                    priority,
                                    assignee: parse_assignee(&task_assignee()),
                                    requested_capabilities: task_capabilities(),
                                    blocked_reason: None,
                                };
                                saving_item.set(true);
                                spawn(async move {
                                    match call(Command::SaveWorkItem { draft, expected_revision: None }).await {
                                        Ok(Reply::WorkItem(_)) => {
                                            task_title.set(String::new());
                                            task_description.set(String::new());
                                            task_goal.set(String::new());
                                            task_parent.set(String::new());
                                            task_assignee.set(String::new());
                                            task_priority.set("Normal".to_owned());
                                            task_capabilities.set(BTreeSet::new());
                                            failure.set(None);
                                        }
                                        Ok(_) => failure.set(Some(protocol_error("gateway did not save the work item"))),
                                        Err(report) => failure.set(Some(report)),
                                    }
                                    saving_item.set(false);
                                    crate::refresh(state).await;
                                });
                            },
                            Icon { name: IconName::Plus, size: IconSize::Sm } "Add work item"
                        }
                    }
                }

                Card {
                    CardHeader {
                        CardTitle { "Project organization" }
                        CardSubtitle { "The reporting tree is derived from parent and team relationships on existing conversations." }
                    }
                    CardBody {
                        if roster.is_empty() {
                            EmptyState {
                                compact: true,
                                title: rsx! { "Coordinator conversation unavailable" },
                                body: rsx! { "Open the project to create or restore its coordinator conversation." }
                            }
                        }
                        div { class: "fc-stack",
                            for thread in &roster {
                                {
                                    let parent = thread.parent.and_then(|id| roster.iter().find(|candidate| candidate.id == id));
                                    let profile = thread.profile.as_ref().map(|profile| profile.name.as_str());
                                    let team = thread.team.as_ref().map(|team| format!("{} · {:?}", team.name, team.role));
                                    let is_manager = thread.id == selected.manager;
                                    rsx! {
                                        Card { key: "{thread.id}", variant: CardVariant::Subtle,
                                            CardBody {
                                                div { class: "fc-cluster fc-cluster--between",
                                                    div { class: "fc-stack",
                                                        strong { "{thread.title}" }
                                                        div { class: "fc-cluster",
                                                            if is_manager { Badge { tone: BadgeTone::Accent, "Project coordinator" } }
                                                            if let Some(profile) = profile { Badge { tone: BadgeTone::Info, "{profile}" } }
                                                            if let Some(team) = team { Badge { tone: BadgeTone::Accent, "{team}" } }
                                                            Badge { tone: if thread.state == a206_core::RunState::Failed { BadgeTone::Danger } else { BadgeTone::Neutral }, "{thread.state:?}" }
                                                        }
                                                        p { class: "fc-u-text-muted",
                                                            if let Some(parent) = parent { "Reports to {parent.title}" } else { "Top-level conversation" }
                                                        }
                                                    }
                                                    LinkButton {
                                                        variant: ButtonVariant::Secondary,
                                                        href: Route::Chat { id: thread.id, split: None, message: None }.to_string(),
                                                        "Open conversation"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn GoalCard(goal: Goal, goals: Vec<Goal>) -> Element {
    let state = use_context::<State>();
    let mut status = use_signal(|| format!("{:?}", goal.status));
    let mut failure = use_signal(|| None::<ErrorReport>);
    let parent = goal
        .parent
        .and_then(|parent| goals.iter().find(|candidate| candidate.id == parent));
    rsx! {
        Card { variant: CardVariant::Subtle,
            CardBody {
                div { class: "fc-cluster fc-cluster--between",
                    div { class: "fc-stack",
                        strong { "{goal.title}" }
                        if let Some(parent) = parent { p { class: "fc-u-text-muted", "Part of {parent.title}" } }
                        p { "{goal.outcome}" }
                    }
                    div { class: "fc-cluster",
                        NativeSelect {
                            value: status(),
                            onchange: move |value| status.set(value),
                            for candidate in GoalStatus::ALL {
                                option { value: "{candidate:?}", "{candidate.label()}" }
                            }
                        }
                        Button {
                            variant: ButtonVariant::Secondary,
                            onclick: move |_| {
                                let Some(status) = parse_goal_status(&status()) else { return; };
                                let draft = GoalDraft {
                                    id: Some(goal.id),
                                    project: goal.project,
                                    parent: goal.parent,
                                    title: goal.title.clone(),
                                    outcome: goal.outcome.clone(),
                                    status,
                                };
                                let expected_revision = goal.revision;
                                spawn(async move {
                                    match call(Command::SaveGoal { draft, expected_revision: Some(expected_revision) }).await {
                                        Ok(Reply::Goal(_)) => failure.set(None),
                                        Ok(_) => failure.set(Some(protocol_error("gateway did not update the goal"))),
                                        Err(report) => failure.set(Some(report)),
                                    }
                                    crate::refresh(state).await;
                                });
                            },
                            "Save status"
                        }
                    }
                }
                if let Some(report) = failure() { ErrorNotice { report, title: "Goal status was not saved".to_string() } }
            }
        }
    }
}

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
                if let Some(reason) = &item.blocked_reason { p { class: "fc-u-text-muted", "Blocker: {reason}" } }
                div { class: "fc-grid-auto",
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
                    div { class: "fc-stack",
                        p { class: "fc-u-text-muted", "Assigned conversation: {thread.state:?}" }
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
                    p { class: "fc-u-text-muted", "Assign a profile or team before starting this item." }
                }
                Button {
                    variant: ButtonVariant::Secondary,
                    onclick: move |_| {
                        let Some(status) = parse_work_status(&status()) else { return; };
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
                            match call(Command::SaveWorkItem { draft, expected_revision: Some(expected_revision) }).await {
                                Ok(Reply::WorkItem(_)) => failure.set(None),
                                Ok(_) => failure.set(Some(protocol_error("gateway did not update the work item"))),
                                Err(report) => failure.set(Some(report)),
                            }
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

fn project_roster(snapshot: &Snapshot, project: &Project) -> Vec<Thread> {
    let mut included = BTreeSet::from([project.manager]);
    let mut pending = vec![project.manager];
    while let Some(parent) = pending.pop() {
        for thread in snapshot
            .threads
            .iter()
            .filter(|thread| thread.parent == Some(parent) && thread.project == Some(project.id))
        {
            if included.insert(thread.id) {
                pending.push(thread.id);
            }
        }
    }
    snapshot
        .threads
        .iter()
        .filter(|thread| included.contains(&thread.id))
        .cloned()
        .collect()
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

fn parse_goal_status(value: &str) -> Option<GoalStatus> {
    GoalStatus::ALL
        .into_iter()
        .find(|status| format!("{status:?}") == value)
}

fn parse_work_status(value: &str) -> Option<WorkStatus> {
    WorkStatus::ALL
        .into_iter()
        .find(|status| format!("{status:?}") == value)
}

fn work_item_launch_failure(item: &WorkItem) -> Option<ErrorReport> {
    match item.run_state {
        Some(a206_core::RunState::Failed) => {
            Some(item.run_error.clone().unwrap_or_else(|| {
                protocol_error("assigned work run failed without an error report")
            }))
        }
        Some(a206_core::RunState::Cancelled) => Some(item.run_error.clone().unwrap_or_else(|| {
            ErrorReport::new(ErrorKind::Cancelled, "assigned work run was cancelled")
        })),
        _ => None,
    }
}

fn parse_priority(value: &str) -> Option<WorkPriority> {
    WorkPriority::ALL
        .into_iter()
        .find(|priority| format!("{priority:?}") == value)
}

fn protocol_error(message: &str) -> ErrorReport {
    ErrorReport::new(ErrorKind::Protocol, message)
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
