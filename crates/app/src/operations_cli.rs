//! Project goals and assigned work items for headless operation.
use a206_core::{
    Command, Goal, GoalDraft, GoalStatus, ModelKey, Reply, RunState, Snapshot, WorkAssignee,
    WorkItem, WorkItemDraft, WorkPriority, WorkStatus,
};
use a206_runtime::client::Client;
use anyhow::{Result, bail};
use clap::{Subcommand, ValueEnum};
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Subcommand)]
pub enum WorkAction {
    /// List goals and work items, optionally limited to one project.
    List {
        #[arg(long)]
        project: Option<Uuid>,
    },
    Goal {
        #[command(subcommand)]
        command: GoalAction,
    },
    Item {
        #[command(subcommand)]
        command: ItemAction,
    },
    /// Explicitly allow or revoke a coordinator's delegation model.
    Model {
        #[command(subcommand)]
        command: ModelAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModelAction {
    /// Allow a discovered provider model for project delegation.
    Allow {
        project: Uuid,
        provider: Uuid,
        model: String,
    },
    /// Revoke a delegation model.
    Deny {
        project: Uuid,
        provider: Uuid,
        model: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum GoalAction {
    /// Add a goal to a project.
    Add {
        project: Uuid,
        title: String,
        outcome: String,
        #[arg(long)]
        parent: Option<Uuid>,
    },
    /// Set a goal's status.
    Status {
        goal: Uuid,
        #[arg(value_enum)]
        status: GoalStatusArg,
    },
}

#[derive(Debug, Subcommand)]
pub enum ItemAction {
    /// Add a task, optionally assigning an existing profile or team.
    Add {
        project: Uuid,
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        goal: Option<Uuid>,
        #[arg(long)]
        parent: Option<Uuid>,
        #[arg(long, value_enum, default_value = "normal")]
        priority: PriorityArg,
        #[arg(long, conflicts_with = "team")]
        profile: Option<String>,
        #[arg(long, conflicts_with = "profile")]
        team: Option<String>,
    },
    /// Change a task's status; blocked tasks require --reason.
    Status {
        item: Uuid,
        #[arg(value_enum)]
        status: WorkStatusArg,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Assign or reassign a task to an existing profile or team.
    Assign {
        item: Uuid,
        #[arg(long, conflicts_with = "team", required_unless_present = "team")]
        profile: Option<String>,
        #[arg(long, conflicts_with = "profile", required_unless_present = "profile")]
        team: Option<String>,
    },
    /// Create the assigned child conversation and send it the task brief.
    Start { item: Uuid },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum GoalStatusArg {
    Active,
    Paused,
    Achieved,
}
impl From<GoalStatusArg> for GoalStatus {
    fn from(value: GoalStatusArg) -> Self {
        match value {
            GoalStatusArg::Active => Self::Active,
            GoalStatusArg::Paused => Self::Paused,
            GoalStatusArg::Achieved => Self::Achieved,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum WorkStatusArg {
    Backlog,
    Todo,
    InProgress,
    Blocked,
    Done,
    Cancelled,
}
impl From<WorkStatusArg> for WorkStatus {
    fn from(value: WorkStatusArg) -> Self {
        match value {
            WorkStatusArg::Backlog => Self::Backlog,
            WorkStatusArg::Todo => Self::Todo,
            WorkStatusArg::InProgress => Self::InProgress,
            WorkStatusArg::Blocked => Self::Blocked,
            WorkStatusArg::Done => Self::Done,
            WorkStatusArg::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PriorityArg {
    Low,
    Normal,
    High,
    Urgent,
}
impl From<PriorityArg> for WorkPriority {
    fn from(value: PriorityArg) -> Self {
        match value {
            PriorityArg::Low => Self::Low,
            PriorityArg::Normal => Self::Normal,
            PriorityArg::High => Self::High,
            PriorityArg::Urgent => Self::Urgent,
        }
    }
}

#[derive(Serialize)]
struct Board<'a> {
    goals: Vec<&'a Goal>,
    work_items: Vec<&'a WorkItem>,
}

pub async fn run(client: &Client, action: WorkAction) -> Result<()> {
    match action {
        WorkAction::List { project } => {
            let snapshot = snapshot(client).await?;
            if project
                .is_some_and(|id| !snapshot.projects.iter().any(|candidate| candidate.id == id))
            {
                bail!("project not found");
            }
            let board = Board {
                goals: snapshot
                    .goals
                    .iter()
                    .filter(|goal| project.is_none_or(|id| goal.project == id))
                    .collect(),
                work_items: snapshot
                    .work_items
                    .iter()
                    .filter(|item| project.is_none_or(|id| item.project == id))
                    .collect(),
            };
            print!("{}", toml::to_string_pretty(&board)?);
            Ok(())
        }
        WorkAction::Goal { command } => goal(client, command).await,
        WorkAction::Item { command } => item(client, command).await,
        WorkAction::Model { command } => {
            let (project, provider, model, allowed) = match command {
                ModelAction::Allow {
                    project,
                    provider,
                    model,
                } => (project, provider, model, true),
                ModelAction::Deny {
                    project,
                    provider,
                    model,
                } => (project, provider, model, false),
            };
            let snapshot = snapshot(client).await?;
            let manager = snapshot
                .projects
                .iter()
                .find(|candidate| candidate.id == project)
                .ok_or_else(|| anyhow::anyhow!("project not found"))?
                .manager;
            match client
                .call(Command::SetSubagentModel {
                    id: manager,
                    model: ModelKey { provider, model },
                    allowed,
                })
                .await?
            {
                Reply::Ok => Ok(()),
                Reply::Error(report) => Err(report.into()),
                _ => bail!("gateway did not update the delegation model"),
            }
        }
    }
}

async fn goal(client: &Client, action: GoalAction) -> Result<()> {
    let draft = match action {
        GoalAction::Add {
            project,
            title,
            outcome,
            parent,
        } => GoalDraft {
            id: None,
            project,
            parent,
            title,
            outcome,
            status: GoalStatus::Active,
        },
        GoalAction::Status { goal, status } => {
            let snapshot = snapshot(client).await?;
            let Some(goal) = snapshot.goals.iter().find(|candidate| candidate.id == goal) else {
                bail!("goal not found");
            };
            let draft = GoalDraft {
                id: Some(goal.id),
                project: goal.project,
                parent: goal.parent,
                title: goal.title.clone(),
                outcome: goal.outcome.clone(),
                status: status.into(),
            };
            return save_goal(client, draft, Some(goal.revision)).await;
        }
    };
    save_goal(client, draft, None).await
}

async fn item(client: &Client, action: ItemAction) -> Result<()> {
    match action {
        ItemAction::Add {
            project,
            title,
            description,
            goal,
            parent,
            priority,
            profile,
            team,
        } => {
            let assignee = match (profile, team) {
                (Some(profile), None) => Some(WorkAssignee::Profile(profile)),
                (None, Some(team)) => Some(WorkAssignee::Team(team)),
                (None, None) => None,
                (Some(_), Some(_)) => bail!("choose either --profile or --team"),
            };
            let draft = WorkItemDraft {
                id: None,
                project,
                parent,
                goal,
                title,
                description,
                status: WorkStatus::Todo,
                priority: priority.into(),
                assignee,
                requested_capabilities: Default::default(),
                blocked_reason: None,
            };
            save_item(client, draft, None).await
        }
        ItemAction::Status {
            item,
            status,
            reason,
        } => {
            let snapshot = snapshot(client).await?;
            let Some(item) = snapshot
                .work_items
                .iter()
                .find(|candidate| candidate.id == item)
            else {
                bail!("work item not found");
            };
            let draft = draft_from(item, status.into(), reason);
            save_item(client, draft, Some(item.revision)).await
        }
        ItemAction::Assign {
            item,
            profile,
            team,
        } => {
            let snapshot = snapshot(client).await?;
            let Some(item) = snapshot
                .work_items
                .iter()
                .find(|candidate| candidate.id == item)
            else {
                bail!("work item not found");
            };
            let assignee = match (profile, team) {
                (Some(profile), None) => Some(WorkAssignee::Profile(profile)),
                (None, Some(team)) => Some(WorkAssignee::Team(team)),
                _ => bail!("choose exactly one of --profile or --team"),
            };
            let mut draft = draft_from(item, item.status, item.blocked_reason.clone());
            draft.assignee = assignee;
            save_item(client, draft, Some(item.revision)).await
        }
        ItemAction::Start { item } => {
            let child = match client.call(Command::StartWorkItem { item }).await? {
                Reply::Thread(child) => child,
                Reply::Error(report) => return Err(report.into()),
                _ => bail!("gateway did not start the work item"),
            };
            println!("{}", child.id);
            work_run_outcome(&child)
        }
    }
}

fn work_run_outcome(thread: &a206_core::Thread) -> Result<()> {
    match thread.state {
        RunState::Failed => match &thread.error {
            Some(report) => Err(report.clone().into()),
            None => bail!("assigned work run failed without an error report"),
        },
        RunState::Cancelled => bail!("assigned work run was cancelled"),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{ErrorKind, ErrorReport, Mode, Thread};

    #[test]
    fn work_run_failure_and_cancellation_are_errors() {
        let mut thread = Thread::new("Assigned".into(), Mode::Plan);
        thread.state = RunState::Failed;
        thread.error = Some(ErrorReport::new(
            ErrorKind::Internal,
            "provider unavailable",
        ));
        assert!(
            work_run_outcome(&thread)
                .unwrap_err()
                .to_string()
                .contains("provider unavailable")
        );
        thread.state = RunState::Cancelled;
        assert!(
            work_run_outcome(&thread)
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
        thread.state = RunState::Complete;
        assert!(work_run_outcome(&thread).is_ok());
    }
}

fn draft_from(
    item: &WorkItem,
    status: WorkStatus,
    blocked_reason: Option<String>,
) -> WorkItemDraft {
    WorkItemDraft {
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
        blocked_reason,
    }
}

async fn save_goal(
    client: &Client,
    draft: GoalDraft,
    expected_revision: Option<u64>,
) -> Result<()> {
    match client
        .call(Command::SaveGoal {
            draft,
            expected_revision,
        })
        .await?
    {
        Reply::Goal(goal) => {
            println!("{}", goal.id);
            Ok(())
        }
        Reply::Error(report) => Err(report.into()),
        _ => bail!("gateway did not save the goal"),
    }
}

async fn save_item(
    client: &Client,
    draft: WorkItemDraft,
    expected_revision: Option<u64>,
) -> Result<()> {
    match client
        .call(Command::SaveWorkItem {
            draft,
            expected_revision,
        })
        .await?
    {
        Reply::WorkItem(item) => {
            println!("{}", item.id);
            Ok(())
        }
        Reply::Error(report) => Err(report.into()),
        _ => bail!("gateway did not save the work item"),
    }
}

async fn snapshot(client: &Client) -> Result<Snapshot> {
    match client.call(Command::Snapshot).await? {
        Reply::Snapshot(snapshot) => Ok(*snapshot),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("gateway did not return its state"),
    }
}
