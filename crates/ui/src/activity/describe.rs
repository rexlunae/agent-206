//! Journal events in words, each with the page or settings dialog section that shows what changed.
use crate::{overlays::SettingsSection, route::Route};
use a206_core::{
    ApprovalOutcome, DownloadState, EventKind, Id, PromptOutcome, RunState, Snapshot,
    graphs::GraphOwner,
};
use fc_dioxus::prelude::*;

/// Where an activity row leads when clicked.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Link {
    Page(Route),
    Settings(SettingsSection),
}

/// One journal event in words, with the destination that shows it.
pub(super) struct Entry {
    pub(super) icon: IconName,
    pub(super) text: String,
    pub(super) link: Option<Link>,
}

pub(super) fn describe(kind: &EventKind, snapshot: &Snapshot) -> Entry {
    let conversation = |id: &Id, text: &dyn Fn(&str) -> String| match snapshot.thread(*id) {
        Some(thread) => (
            text(&format!("“{}”", thread.title)),
            Some(Link::Page(Route::chat(*id))),
        ),
        None => (text("a conversation that no longer exists"), None),
    };
    let (icon, (text, link)) = match kind {
        EventKind::ThreadChanged { id } => (
            IconName::Sparkles,
            conversation(id, &|c| format!("Conversation {c} changed")),
        ),
        EventKind::ThreadCreated { id } => (
            IconName::Plus,
            conversation(id, &|c| format!("Conversation {c} started")),
        ),
        // The journal keeps no earlier title, so only the current one is named.
        EventKind::ThreadRenamed { id } => (
            IconName::Edit,
            conversation(id, &|c| format!("Conversation renamed; now called {c}")),
        ),
        EventKind::ThreadDeleted { .. } => {
            (IconName::Trash, ("Conversation deleted".to_owned(), None))
        }
        EventKind::RunEnded { thread, state } => {
            let (icon, ended) = match state {
                RunState::Failed => (IconName::Error, "failed"),
                RunState::Cancelled => (IconName::Close, "was stopped"),
                RunState::Complete => (IconName::Check, "finished"),
                // Not sent by the gateway; said without claiming success.
                RunState::Idle | RunState::Running | RunState::Cancelling => {
                    (IconName::Info, "ended")
                }
            };
            (
                icon,
                conversation(thread, &|c| format!("Reply {ended} in {c}")),
            )
        }
        EventKind::BackendActivity { thread, title } => (
            IconName::Terminal,
            conversation(thread, &|c| format!("{title} (in {c})")),
        ),
        EventKind::ApprovalRequested { thread, .. } => (
            IconName::Bell,
            conversation(thread, &|c| {
                format!("A tool call is waiting for approval in {c}")
            }),
        ),
        EventKind::ApprovalResolved {
            thread, outcome, ..
        } => {
            let outcome = match outcome {
                ApprovalOutcome::Approved => "approved",
                ApprovalOutcome::Denied => "denied",
                ApprovalOutcome::Expired => "expired unanswered",
                ApprovalOutcome::Revoked => "withdrawn when its permission changed",
            };
            (
                IconName::Check,
                conversation(thread, &|c| format!("Tool call {outcome} in {c}")),
            )
        }
        EventKind::PromptRequested { thread, .. } => (
            IconName::Help,
            conversation(thread, &|c| format!("The agent asked a question in {c}")),
        ),
        EventKind::PromptResolved {
            thread, outcome, ..
        } => {
            let outcome = match outcome {
                PromptOutcome::Answered => "answered",
                PromptOutcome::Declined => "declined",
                PromptOutcome::Expired => "expired unanswered",
            };
            (
                IconName::Check,
                conversation(thread, &|c| format!("Question {outcome} in {c}")),
            )
        }
        EventKind::AppRequested { thread, .. } => (
            IconName::Help,
            conversation(thread, &|c| format!("The agent asked for a change in {c}")),
        ),
        EventKind::AppRequestSettled { thread, state, .. } => (
            IconName::Check,
            conversation(thread, &|c| {
                format!("Change request {} in {c}", state.name())
            }),
        ),
        EventKind::CatalogChanged { provider } => {
            let name = snapshot
                .settings
                .providers
                .iter()
                .find(|entry| entry.id == *provider)
                .map_or("a removed connection", |entry| entry.label.as_str());
            (
                IconName::Refresh,
                (
                    format!("Model list updated for {name}"),
                    Some(Link::Settings(SettingsSection::Connections)),
                ),
            )
        }
        EventKind::DownloadChanged(download) => {
            let what = match download.state {
                DownloadState::Queued => "queued",
                DownloadState::Running => "in progress",
                DownloadState::Complete => "finished",
                DownloadState::Failed => "failed",
                DownloadState::Cancelled => "cancelled",
            };
            (
                IconName::Download,
                (
                    format!("Download {what}: {}", download.name),
                    Some(Link::Page(Route::Downloads {})),
                ),
            )
        }
        EventKind::SettingsChanged => (
            IconName::Settings,
            (
                "Settings saved".to_owned(),
                Some(Link::Settings(SettingsSection::Gateway)),
            ),
        ),
        EventKind::ProjectChanged { id } => {
            let name = snapshot
                .projects
                .iter()
                .find(|project| project.id == *id)
                .map_or("A removed project", |project| project.name.as_str());
            (
                IconName::Folder,
                (
                    format!("Project {name} changed"),
                    Some(Link::Page(Route::Projects {})),
                ),
            )
        }
        EventKind::GoalChanged { project, goal } => {
            let title = snapshot
                .goals
                .iter()
                .find(|entry| entry.id == *goal)
                .map_or("A removed goal", |entry| entry.title.as_str());
            (
                IconName::Check,
                (
                    format!("Goal {title} changed"),
                    Some(Link::Page(Route::Work {
                        project: Some(*project),
                    })),
                ),
            )
        }
        EventKind::WorkItemChanged { project, item } => {
            let title = snapshot
                .work_items
                .iter()
                .find(|entry| entry.id == *item)
                .map_or("A removed work item", |entry| entry.title.as_str());
            (
                IconName::Edit,
                (
                    format!("Work item {title} changed"),
                    Some(Link::Page(Route::Work {
                        project: Some(*project),
                    })),
                ),
            )
        }
        EventKind::MessengerChanged { name } => (
            IconName::Send,
            (
                format!("Messenger {name} changed"),
                Some(Link::Settings(SettingsSection::Messengers)),
            ),
        ),
        EventKind::McpServerChanged { name } => (
            IconName::Code,
            (
                format!("MCP server {name} changed"),
                Some(Link::Page(Route::Extensions {})),
            ),
        ),
        EventKind::ExtensionChanged { id } => {
            let name = snapshot
                .plugin(id)
                .map_or(id.as_str(), |plugin| plugin.name.as_str());
            (
                IconName::Plus,
                (
                    format!("Extension {name} changed"),
                    Some(Link::Page(Route::Extensions {})),
                ),
            )
        }
        EventKind::JoshuaChanged { id } => {
            let name = snapshot
                .joshua_instance(*id)
                .map_or("a Joshua engine", |inst| inst.config.name.as_str());
            (
                IconName::Terminal,
                (
                    format!("Joshua engine {name} updated"),
                    Some(Link::Settings(SettingsSection::Joshua)),
                ),
            )
        }
        EventKind::JoshuaRemoved { .. } => (
            IconName::Terminal,
            (
                "Joshua engine removed".to_owned(),
                Some(Link::Settings(SettingsSection::Joshua)),
            ),
        ),
        EventKind::JobChanged { id } => (
            IconName::Clock,
            match snapshot.jobs.iter().find(|job| job.id == *id) {
                Some(job) => conversation(&job.thread, &|c| {
                    format!("Scheduled message {} changed in {c}", job.name)
                }),
                None => ("A removed scheduled message changed".to_owned(), None),
            },
        ),
        EventKind::GraphChanged { owner, name } => (
            IconName::GitBranch,
            match owner {
                GraphOwner::Agent { agent } => (
                    format!("Decision graph {name} of agent {agent} changed"),
                    Some(Link::Page(Route::Agent {
                        id: agent.clone(),
                        gateway: None,
                    })),
                ),
                GraphOwner::Project { project } => {
                    let project = snapshot
                        .projects
                        .iter()
                        .find(|p| p.id == *project)
                        .map_or("a removed project", |p| p.name.as_str());
                    (format!("Decision graph {name} of {project} changed"), None)
                }
                GraphOwner::Gateway => (format!("Decision graph {name} changed"), None),
            },
        ),
    };
    Entry { icon, text, link }
}

/// How long before `now` an event at `at` happened, both in Unix seconds.
pub(super) fn ago(now: u64, at: u64) -> String {
    let seconds = now.saturating_sub(at);
    let (count, unit) = match seconds {
        0..60 => return "Just now".to_owned(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}
