//! Where an agent works: its staffing on each project, which is where the
//! user grants it access there (AGT-030). Staffing is in the snapshot.
use crate::{
    Saving, State,
    agent_files::Toggle,
    error::ErrorNotice,
    forms::{FormDialog, PageSection},
};
use a206_core::{Agent, Capability, Command, Staffing, ToolBudget};
use fc_dioxus::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// What the form is open on.
#[derive(Clone, PartialEq)]
enum Open {
    New,
    Change(Staffing),
    Remove(Staffing),
}

/// The projects the agent is staffed on, and staffing it on another.
#[component]
pub(super) fn Staffed(agent: Agent) -> Element {
    let state = use_context::<State>();
    let id = agent.definition.id.clone();
    let records = {
        let id = id.clone();
        crate::use_snapshot(move |snapshot| {
            snapshot
                .staffing
                .iter()
                .filter(|staffing| staffing.agent == id)
                .map(|staffing| {
                    let project = snapshot
                        .projects
                        .iter()
                        .find(|project| project.id == staffing.project)
                        .map_or_else(
                            || staffing.project.to_string(),
                            |project| project.name.clone(),
                        );
                    (project, staffing.clone())
                })
                .collect::<Vec<_>>()
        })
    };
    let unstaffed = {
        let id = id.clone();
        crate::use_snapshot(move |snapshot| {
            snapshot
                .projects
                .iter()
                .filter(|project| {
                    !snapshot
                        .staffing
                        .iter()
                        .any(|staffing| staffing.agent == id && staffing.project == project.id)
                })
                .map(|project| (project.id, project.name.clone()))
                .collect::<Vec<_>>()
        })
    };
    let mut open = use_signal(|| None::<Open>);
    let disabled = agent.definition.disabled;
    let name = agent.definition.name.clone();
    let has_any_projects = crate::use_snapshot(|s| !s.projects.is_empty());
    rsx! {
        PageSection { title: "Projects",
            note: "Where it works. On each project you grant what it may do there, within the most it may hold.",
            actions: rsx! {
                if has_any_projects() {
                    Button { variant: ButtonVariant::Secondary, size: ButtonSize::Sm, availability: Availability::enabled_when(!unstaffed.read().is_empty()),
                        onclick: move |_| open.set(Some(Open::New)),
                        Icon { name: IconName::Plus, size: IconSize::Sm } "Add project" }
                } else {
                    LinkButton { variant: ButtonVariant::Secondary, size: ButtonSize::Sm, href: crate::route::Route::Projects {}.to_string(),
                        Icon { name: IconName::Folder, size: IconSize::Sm } "Create a project" }
                }
            },
            if records.read().is_empty() {
                Text { tone: TextTone::Muted,
                    if has_any_projects() {
                        "Not staffed on any project yet, so it takes no tickets and cannot be talked to."
                    } else {
                        "No projects exist yet. Create a project first, then staff this agent on it."
                    }
                }
            }
            List { divided: true,
                for (project, staffing) in records.read().iter().cloned() {
                    ListItem { key: "{staffing.project}",
                        headline: rsx! { "{project}" },
                        supporting: rsx! { {grant_summary(&staffing)} },
                        trailing: rsx! { Cluster {
                            if staffing.default { Badge { tone: BadgeTone::Success, "Default" } }
                            MenuButton { label: AccessibleName::try_from(format!("Staffing on {project}")).unwrap_or(name!("Staffing")),
                                icon_label: AccessibleName::try_from(format!("Staffing on {project}")).unwrap_or(name!("Staffing")),
                                size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                                entries: row_entries(!disabled && state.ready()),
                                onselect: {
                                    let (agent, title) = (id.clone(), name.clone());
                                    move |chosen: String| match chosen.as_str() {
                                        TALK => crate::dispatch(state, Command::StartAgentConversation { project: staffing.project, agent: agent.clone(), title: title.clone() }),
                                        CHANGE => open.set(Some(Open::Change(staffing.clone()))),
                                        REMOVE => open.set(Some(Open::Remove(staffing.clone()))),
                                        _ => {}
                                    }
                                },
                                Icon { name: IconName::MoreHorizontal, size: IconSize::Sm }
                            }
                        } },
                    }
                }
            }
        }
        match open() {
            Some(Open::New) => rsx! { StaffingDialog { agent: agent.clone(), expected: None, projects: unstaffed.read().clone(), onclose: move |_| open.set(None) } },
            Some(Open::Change(staffing)) => rsx! { StaffingDialog { agent: agent.clone(), expected: Some(staffing), projects: Vec::new(), onclose: move |_| open.set(None) } },
            Some(Open::Remove(staffing)) => rsx! { RemoveDialog { name: agent.definition.name.clone(), staffing, onclose: move |_| open.set(None) } },
            None => rsx! {},
        }
    }
}

const TALK: &str = "talk";
const CHANGE: &str = "change";
const REMOVE: &str = "remove";

/// What can be done with one staffing record: talking to the agent there only
/// when its function holds conversations and it can start one now.
fn row_entries(can_talk: bool) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    if can_talk {
        entries.push(MenuEntry::item(TALK, "Talk to it here"));
    }
    entries.push(MenuEntry::item(CHANGE, "Change what it may do"));
    entries.push(MenuEntry::Item {
        id: REMOVE.into(),
        label: "Remove from the project".into(),
        shortcut: None,
        danger: true,
        disabled: false,
    });
    entries
}

/// What a staffing record grants, in a line.
fn grant_summary(staffing: &Staffing) -> String {
    let (here, beyond): (Vec<Capability>, Vec<Capability>) = staffing
        .capabilities
        .iter()
        .partition(|c| c.toward_project());
    let mut grants = match here.len() {
        0 => "No capabilities granted".to_owned(),
        1 => "1 capability granted".to_owned(),
        n => format!("{n} capabilities granted"),
    };
    // An older record may grant what now goes on the agent: it no longer
    // applies here, and the next change drops it.
    if !beyond.is_empty() {
        let names: Vec<&str> = beyond.iter().map(|c| c.label()).collect();
        grants.push_str(&format!(
            " · no longer granted here, grant on the agent instead: {}",
            names.join(", ")
        ));
    }
    let budget = format!(
        "{} rounds and {} tool calls a run",
        staffing.budget.rounds, staffing.budget.tool_calls
    );
    match staffing.daily_tokens {
        Some(tokens) => format!("{grants} · {budget} · {tokens} tokens a day"),
        None => format!("{grants} · {budget}"),
    }
}

/// Staffing the agent on a project, or changing its staffing there.
#[component]
fn StaffingDialog(
    agent: Agent,
    expected: Option<Staffing>,
    /// The projects it can be staffed on, when it is new.
    projects: Vec<(Uuid, String)>,
    onclose: EventHandler<()>,
) -> Element {
    let state = use_context::<State>();
    let start = expected.clone();
    let mut project = use_signal(|| {
        start
            .as_ref()
            .map(|s| s.project)
            .or_else(|| projects.first().map(|(id, _)| *id))
    });
    // Nothing is granted until it is ticked (deny by default).
    let mut granted = use_signal(|| {
        start
            .as_ref()
            // What acts beyond the project is granted on the agent: an
            // older record's grant of it counts for nothing and goes with
            // this change.
            .map(|s| {
                s.capabilities
                    .iter()
                    .copied()
                    .filter(|c| c.toward_project())
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default()
    });
    let was_default = start.as_ref().is_some_and(|s| s.default);
    let mut default = use_signal(|| was_default);
    let mut daily = use_signal(|| {
        start
            .as_ref()
            .and_then(|s| s.daily_tokens)
            .map(|t| t.to_string())
            .unwrap_or_default()
    });
    let budget = start.as_ref().map(|s| s.budget).unwrap_or_default();
    let tools: BTreeMap<_, _> = start
        .as_ref()
        .map(|s| s.tool_permissions.clone())
        .unwrap_or_default();
    let project_value = use_memo(move || project().map(|id| id.to_string()));
    // Only what acts on the project is granted here (AGT-030).
    let ceiling: Vec<Capability> = agent
        .ceiling()
        .into_iter()
        .filter(|c| c.toward_project())
        .collect();
    let daily_tokens = parse_daily(&daily());
    let ready = project().is_some() && daily_tokens.is_ok();
    let id = agent.definition.id.clone();
    rsx! { FormDialog {
        title: if expected.is_some() { format!("Change {}'s staffing", agent.definition.name) } else { format!("Staff {} on a project", agent.definition.name) },
        submit: if expected.is_some() { "Save staffing".to_owned() } else { "Staff it".to_owned() },
        ready,
        onclose,
        onsubmit: move |saving: Saving| {
            let (Some(project), Ok(daily_tokens)) = (project(), parse_daily(&daily.peek())) else { return };
            let staffing = Staffing {
                agent: id.clone(),
                project,
                capabilities: granted.peek().clone(),
                tool_permissions: tools.clone(),
                budget: ToolBudget { ..budget },
                daily_tokens,
                default: default(),
            };
            crate::submit(state, Command::SetStaffing { staffing, expected: expected.clone() }, saving);
        },
        if start.is_none() {
            Field { label: rsx! { "Project" },
                Select { label: name!("Project to staff it on"), value: ReadSignal::from(project_value),
                    options: projects.iter().map(|(id, name)| SelectChoice::new(id.to_string(), name.clone())).collect(),
                    onchange: move |value: String| project.set(value.parse().ok()) }
            }
        }
        Field { label: rsx! { "What it may do on this project" }, hint: rsx! { "Only what you tick. It cannot hold more than its definition allows. What acts beyond this project, such as the network or credentials, is granted on the agent itself." },
            Stack {
                if ceiling.is_empty() { Text { tone: TextTone::Muted, "Its definition allows nothing that acts on a project." } }
                for capability in ceiling.iter().copied() {
                    Toggle { key: "{capability:?}", label: rsx! { "{capability.label()}" }, selected: granted.read().contains(&capability),
                        onchange: move |on: bool| granted.with_mut(|set| grant(set, capability, on)) }
                }
            }
        }
        // The default moves only by making another agent the default, so the
        // current one is not a switch that could be turned off to no effect.
        if was_default {
            Text { strong { "The project's default agent." } " To change that, make another agent staffed here the default." }
        } else {
            Toggle { label: rsx! { "Make it the project's default agent" }, selected: default(), onchange: move |on| default.set(on) }
        }
        Text { tone: TextTone::Muted, "The default is the agent the app offers first for the project, such as the owner of a new ticket. Routing conversations and unassigned tickets to it is not built yet. The first agent staffed on a project is its default." }
        Field { label: rsx! { "Tokens a day" }, hint: rsx! { "Optional, and recorded only for now: the gateway does not yet stop an agent at this number." },
            Input { value: ReadSignal::from(daily), oninput: move |value| daily.set(value), invalid: daily_tokens.is_err(), placeholder: "No limit" }
        }
    } }
}

/// The daily token budget typed, or why it is not one.
fn parse_daily(text: &str) -> Result<Option<u64>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<u64>().map(Some).map_err(|_| ())
}

fn grant(set: &mut BTreeSet<Capability>, capability: Capability, on: bool) {
    if on {
        set.insert(capability);
    } else {
        set.remove(&capability);
    }
}

/// Removing the agent's staffing on a project, once confirmed (AGT-033).
#[component]
fn RemoveDialog(name: String, staffing: Staffing, onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let at = staffing.project;
    let project = crate::use_snapshot(move |snapshot| {
        snapshot
            .projects
            .iter()
            .find(|project| project.id == at)
            .map(|project| project.name.clone())
    });
    let label = project().unwrap_or_else(|| "this project".to_owned());
    let is_default = staffing.default;
    rsx! { FormDialog { title: format!("Take {name} off {label}?"), submit: "Remove staffing".to_owned(), ready: true, onclose,
        onsubmit: move |saving: Saving| crate::submit(state, Command::RemoveStaffing { expected: staffing.clone() }, saving),
        Text { "Its runs on this project stop. Its open tickets there stay assigned to it and show as waiting on an unstaffed agent until you reassign them." }
        if is_default {
            ErrorNotice { report: a206_core::ErrorReport::new(a206_core::ErrorKind::InvalidRequest, "This is the project's default agent. Make another agent the default first, unless it is the only one staffed there."), title: "The default agent".to_string() }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_daily_budget_is_a_number_or_nothing() {
        assert_eq!(parse_daily(""), Ok(None));
        assert_eq!(parse_daily(" 5000 "), Ok(Some(5000)));
        assert!(parse_daily("lots").is_err());
        assert!(parse_daily("-1").is_err());
    }

    #[test]
    fn granting_adds_and_takes_away() {
        let mut set = BTreeSet::new();
        grant(&mut set, Capability::ReadWorkspace, true);
        assert!(set.contains(&Capability::ReadWorkspace));
        grant(&mut set, Capability::ReadWorkspace, false);
        assert!(set.is_empty());
    }

    #[test]
    fn a_grant_beyond_the_project_shows_as_no_longer_granted_here() {
        let mut staffing = Staffing {
            agent: "rae".into(),
            project: Uuid::new_v4(),
            capabilities: [Capability::ReadWorkspace].into(),
            tool_permissions: BTreeMap::new(),
            budget: ToolBudget::default(),
            daily_tokens: None,
            default: false,
        };
        let plain = grant_summary(&staffing);
        assert!(plain.starts_with("1 capability granted"));
        assert!(!plain.contains("no longer"));
        staffing.capabilities.insert(Capability::Network);
        let old = grant_summary(&staffing);
        assert!(old.starts_with("1 capability granted"));
        assert!(old.contains(Capability::Network.label()));
        assert!(old.contains("no longer granted here"));
    }
}
