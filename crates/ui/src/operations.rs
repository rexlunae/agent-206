//! The Work board: a project's goals, its assigned work and the
//! conversations that do it.
use crate::{PageFrame, State, call, error::ErrorNotice, route::Route};
use a206_core::{
    AgentProfiles, AgentTeams, Command, ErrorKind, ErrorReport, GoalStatus, Project, Reply,
    Snapshot, Thread, WorkStatus,
};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use std::fmt::Debug;
use uuid::Uuid;
mod goals;
mod items;
mod roster;

async fn load_agents() -> Result<(AgentProfiles, AgentTeams), ErrorReport> {
    let profiles = match call(Command::AgentProfiles).await? {
        Reply::AgentProfiles(profiles) => profiles,
        _ => return Err(protocol_error("gateway did not list agent profiles")),
    };
    let teams = match call(Command::AgentTeams).await? {
        Reply::AgentTeams(teams) => teams,
        _ => return Err(protocol_error("gateway did not list agent teams")),
    };
    Ok((profiles, teams))
}

/// The work board of `project`, or of the first project when it is gone.
#[component]
pub(crate) fn Work(project: Option<Uuid>) -> Element {
    let effective = crate::use_snapshot(move |snapshot| {
        project
            .filter(|id| {
                snapshot
                    .projects
                    .iter()
                    .any(|candidate| candidate.id == *id)
            })
            .or_else(|| snapshot.projects.first().map(|candidate| candidate.id))
    });
    let effective = effective();
    rsx! { WorkBoard { key: "{effective:?}", project: effective } }
}

/// The agent profiles and teams work can be assigned to, and the failure
/// to list them.
#[derive(Clone, Copy, PartialEq)]
struct Agents {
    profiles: Signal<AgentProfiles>,
    teams: Signal<AgentTeams>,
    failure: Signal<Option<ErrorReport>>,
}
impl Agents {
    fn reload(mut self) {
        spawn(async move {
            match load_agents().await {
                Ok((profiles, teams)) => {
                    self.profiles.set(profiles);
                    self.teams.set(teams);
                    self.failure.set(None);
                }
                Err(report) => self.failure.set(Some(report)),
            }
        });
    }
}
fn use_agents() -> Agents {
    let agents = Agents {
        profiles: use_signal(AgentProfiles::default),
        teams: use_signal(AgentTeams::default),
        failure: use_signal(|| None),
    };
    use_hook(move || agents.reload());
    agents
}

#[component]
fn WorkBoard(project: Option<Uuid>) -> Element {
    let state = use_context::<State>();
    let agents = use_agents();
    let mut failure = use_signal(|| None::<ErrorReport>);
    let board_data = crate::use_snapshot(move |snapshot| {
        let projects = snapshot.projects.clone();
        let selected = project
            .and_then(|id| projects.iter().find(|candidate| candidate.id == id))
            .or_else(|| projects.first())
            .cloned();
        let Some(selected) = selected else {
            return (projects, None);
        };
        let goals: Vec<_> = snapshot
            .goals
            .iter()
            .filter(|goal| goal.project == selected.id)
            .cloned()
            .collect();
        let items: Vec<_> = snapshot
            .work_items
            .iter()
            .filter(|item| item.project == selected.id)
            .cloned()
            .collect();
        let manager_grants = snapshot
            .thread(selected.manager)
            .map(|thread| thread.grant.capabilities.clone())
            .unwrap_or_default();
        let roster: Vec<_> = project_roster(snapshot, &selected)
            .into_iter()
            .map(|thread| crate::without_messages(&thread))
            .collect();
        (
            projects,
            Some((selected, goals, items, manager_grants, roster)),
        )
    });
    let (projects, selected_data) = board_data.read().clone();
    let page = |body: Element| {
        rsx! { PageFrame {
            icon: IconName::Check,
            title: "Work board",
            description: "A project's tickets, who holds each one now, and its goals, work items and delegation tree.",
            {body}
        } }
    };
    let Some((selected, goals, items, manager_grants, roster)) = selected_data else {
        return page(rsx! {
            EmptyState {
                title: rsx! { "Create a project to organize work" },
                body: rsx! { "Goals and assigned work items belong to a project. Create one before setting up its board." },
                icon: rsx! { Icon { name: IconName::Folder } },
                actions: rsx! { LinkButton { href: Route::Projects {}.to_string(), variant: ButtonVariant::Primary, "Open projects" } }
            }
        });
    };
    let active_goals = goals
        .iter()
        .filter(|goal| goal.status == GoalStatus::Active)
        .count();
    let open_items = items
        .iter()
        .filter(|item| !matches!(item.status, WorkStatus::Done | WorkStatus::Cancelled))
        .count();
    page(rsx! {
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
        // A panel left for another tab stays as it was, so an edit in
        // progress is there on the way back.
        Tabs { label: name!("Work"), default_value: "tickets",
            tabs: rsx! {
                Tab { value: "tickets", "Tickets" }
                Tab { value: "motion", "In motion" }
                Tab { value: "goals", "Goals and work items" }
            },
            crate::tickets::TicketsBoard { key: "{selected.id}", project: selected.id }
            TabPanel { value: "goals", keep_mounted: true,
              Stack {
                if let Some(report) = (agents.failure)() {
                    ErrorNotice { report, title: "Agent assignments unavailable".to_string(),
                        dismiss: move |_| { let mut failure = agents.failure; failure.set(None); } }
                    Button { variant: ButtonVariant::Secondary, onclick: move |_| agents.reload(), "Refresh profiles and teams" }
                }
                if let Some(report) = failure() {
                    ErrorNotice { report, title: "Work operation failed".to_string(),
                        dismiss: move |_| failure.set(None) }
                }
                GridAuto {
                    Count { label: name!("Goals"), title: "Active goals", count: active_goals, meta: "Project outcomes" }
                    Count { label: name!("Work items"), title: "Open work", count: open_items, meta: "Assigned tasks and blockers" }
                    Count { label: name!("Delegated conversations"), title: "Project agents", count: roster.len(), meta: "Including the coordinator" }
                }
                goals::Goals { project: selected.id, goals: goals.clone() }
                items::AssignedWork { project: selected.id, goals, items, roster: roster.clone(), manager_grants, agents, failure }
                roster::Organization { roster, manager: selected.manager }
              }
            }
        }
    })
}

/// A count shown as a metric.
#[component]
fn Count(label: AccessibleName, title: &'static str, count: usize, meta: &'static str) -> Element {
    rsx! { Metric { label, title: rsx! { "{title}" }, value: Some(count as f64), display: count.to_string(), meta: rsx! { "{meta}" } } }
}

/// The project's coordinator and every conversation delegated beneath it.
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

/// The choice among `all` whose Debug name is `value`, as the selects on
/// this board name their options.
fn parse_named<T: Debug>(all: impl IntoIterator<Item = T>, value: &str) -> Option<T> {
    all.into_iter()
        .find(|choice| format!("{choice:?}") == value)
}

fn protocol_error(message: &str) -> ErrorReport {
    ErrorReport::new(ErrorKind::Protocol, message)
}

/// Send `command`; `Err` unless the gateway answers as `saved` expects, in
/// which case `refused` names what it did not do.
async fn save(
    command: Command,
    saved: impl Fn(&Reply) -> bool,
    refused: &str,
) -> Result<(), ErrorReport> {
    let reply = call(command).await?;
    if saved(&reply) {
        Ok(())
    } else {
        Err(protocol_error(refused))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_choices_parse_by_their_option_values() {
        for status in WorkStatus::ALL {
            assert_eq!(
                parse_named(WorkStatus::ALL, &format!("{status:?}")),
                Some(status)
            );
        }
        assert_eq!(parse_named(GoalStatus::ALL, ""), None);
    }
}
