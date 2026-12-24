//! Project goals and assigned work items for gateway-managed operations.
use crate::{Capability, ErrorReport, Id, Project, RunState, Thread};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_TITLE: usize = 160;
pub const MAX_DESCRIPTION: usize = 8 * 1024;
pub const MAX_BLOCKED_REASON: usize = 2 * 1024;
pub const MAX_GOALS_PER_PROJECT: usize = 256;
pub const MAX_WORK_ITEMS_PER_PROJECT: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    Active,
    Paused,
    Achieved,
}
impl GoalStatus {
    pub const ALL: [Self; 3] = [Self::Active, Self::Paused, Self::Achieved];

    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Paused => "Paused",
            Self::Achieved => "Achieved",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub id: Id,
    pub project: Id,
    pub parent: Option<Id>,
    pub title: String,
    pub outcome: String,
    pub status: GoalStatus,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalDraft {
    pub id: Option<Id>,
    pub project: Id,
    pub parent: Option<Id>,
    pub title: String,
    pub outcome: String,
    pub status: GoalStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkStatus {
    Backlog,
    Todo,
    InProgress,
    Blocked,
    Done,
    Cancelled,
}
impl WorkStatus {
    pub const ALL: [Self; 6] = [
        Self::Backlog,
        Self::Todo,
        Self::InProgress,
        Self::Blocked,
        Self::Done,
        Self::Cancelled,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Backlog => "Backlog",
            Self::Todo => "To do",
            Self::InProgress => "In progress",
            Self::Blocked => "Blocked",
            Self::Done => "Done",
            Self::Cancelled => "Cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkPriority {
    Low,
    Normal,
    High,
    Urgent,
}
impl WorkPriority {
    pub const ALL: [Self; 4] = [Self::Low, Self::Normal, Self::High, Self::Urgent];

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Normal => "Normal",
            Self::High => "High",
            Self::Urgent => "Urgent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkAssignee {
    Profile(String),
    Team(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    pub id: Id,
    pub project: Id,
    pub parent: Option<Id>,
    pub goal: Option<Id>,
    pub title: String,
    pub description: String,
    pub status: WorkStatus,
    pub priority: WorkPriority,
    pub assignee: Option<WorkAssignee>,
    pub requested_capabilities: BTreeSet<Capability>,
    pub blocked_reason: Option<String>,
    pub thread: Option<Id>,
    #[serde(default)]
    pub brief_admitted: bool,
    #[serde(default)]
    pub run_state: Option<RunState>,
    #[serde(default)]
    pub run_error: Option<ErrorReport>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItemDraft {
    pub id: Option<Id>,
    pub project: Id,
    pub parent: Option<Id>,
    pub goal: Option<Id>,
    pub title: String,
    pub description: String,
    pub status: WorkStatus,
    pub priority: WorkPriority,
    pub assignee: Option<WorkAssignee>,
    pub requested_capabilities: BTreeSet<Capability>,
    pub blocked_reason: Option<String>,
}

impl WorkItem {
    pub fn prompt(&self, goal: Option<&Goal>) -> String {
        let mut prompt = format!(
            "Complete this assigned work item.\n\n## Task\n{}\n",
            self.title
        );
        if !self.description.is_empty() {
            prompt.push_str(&format!("\n{}\n", self.description));
        }
        if let Some(goal) = goal {
            prompt.push_str(&format!(
                "\n## Project goal\n{}\n\n{}\n",
                goal.title, goal.outcome
            ));
        }
        prompt.push_str(
            "\nReport progress, blockers, and completion in your response. Tool calls remain subject to the conversation's existing permissions and approvals.",
        );
        prompt
    }
}

/// The project's coordinator and every conversation delegated beneath it.
pub fn roster<'a>(threads: &'a [Thread], project: &Project) -> Vec<&'a Thread> {
    let mut included = BTreeSet::from([project.manager]);
    let mut pending = vec![project.manager];
    while let Some(parent) = pending.pop() {
        for thread in threads {
            if thread.parent == Some(parent)
                && thread.project == Some(project.id)
                && included.insert(thread.id)
            {
                pending.push(thread.id);
            }
        }
    }
    threads
        .iter()
        .filter(|thread| included.contains(&thread.id))
        .collect()
}
