//! The Graphs page (GRF-060): every decision graph the gateway keeps, by
//! owner, with its nodes, branches, revision, state and recent runs, and
//! controls to disable, enable and delete it. Graphs live in the gateway's
//! database, not the snapshot, so the list is read fresh and follows every
//! change the gateway records.
use crate::{
    PageFrame, State, dispatch,
    error::ErrorNotice,
    forms::PageSection,
    fresh::{Fresh, unexpected, use_fresh},
    route::Route,
};
use a206_core::{
    Command, ErrorReport, Reply,
    graphs::{Condition, GraphDetail, GraphOutcome, GraphOwner, GraphSummary, MAX_RUNS, Node},
};
use fc_dioxus::prelude::*;
use std::collections::BTreeMap;

fn decode_list(reply: Reply) -> Result<Vec<GraphSummary>, ErrorReport> {
    match reply {
        Reply::Graphs(graphs) => Ok(graphs),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("the decision graphs")),
    }
}

fn decode_detail(reply: Reply) -> Result<GraphDetail, ErrorReport> {
    match reply {
        Reply::Graph(detail) => Ok(*detail),
        Reply::Error(report) => Err(report),
        _ => Err(unexpected("the decision graph")),
    }
}

/// Whose graphs a section shows, in words.
fn owner_heading(owner: &GraphOwner, projects: &BTreeMap<uuid::Uuid, String>) -> String {
    match owner {
        GraphOwner::Agent { agent } => format!("Agent {agent}"),
        GraphOwner::Project { project } => match projects.get(project) {
            Some(name) => format!("Project {name}, conversations without an agent"),
            None => "A project that no longer exists".to_owned(),
        },
        GraphOwner::Gateway => "Conversations without an agent or project".to_owned(),
    }
}

/// How a run ended, as a badge.
pub(crate) fn outcome_badge(outcome: &GraphOutcome) -> (BadgeTone, String) {
    match outcome {
        GraphOutcome::Running => (BadgeTone::Info, "Running".to_owned()),
        GraphOutcome::Completed { node } => (BadgeTone::Success, format!("Finished at {node}")),
        GraphOutcome::HandedBack { why } => (BadgeTone::Warning, format!("Handed back: {why}")),
        GraphOutcome::Cancelled => (BadgeTone::Neutral, "Cancelled".to_owned()),
    }
}

/// A condition in words.
fn condition(condition: &Condition) -> String {
    match condition {
        Condition::Succeeded => "it succeeded".to_owned(),
        Condition::Failed => "it failed".to_owned(),
        Condition::OutputContains { text } => format!("its output contains “{text}”"),
        Condition::OutputMatches { pattern } => format!("its output matches /{pattern}/"),
        Condition::Captured { name } => format!("{name} was captured"),
    }
}

/// Where a tool node goes next, one line per branch.
fn branch_lines(node: &Node) -> Vec<String> {
    let Node::Tool {
        branches,
        otherwise,
        ..
    } = node
    else {
        return vec![];
    };
    let mut lines: Vec<String> = branches
        .iter()
        .map(|branch| {
            if branch.when.is_empty() {
                format!("then {}", branch.to)
            } else {
                let when: Vec<String> = branch.when.iter().map(condition).collect();
                format!("if {}: {}", when.join(" and "), branch.to)
            }
        })
        .collect();
    lines.push(match otherwise {
        Some(to) => format!("otherwise: {to}"),
        None => "otherwise: hand back to the model".to_owned(),
    });
    lines
}

#[component]
pub(crate) fn Graphs() -> Element {
    let graphs: Fresh<Vec<GraphSummary>> =
        use_fresh(true, || Command::Graphs { owner: None }, decode_list);
    let projects = crate::use_snapshot(|snapshot| {
        snapshot
            .projects
            .iter()
            .map(|p| (p.id, p.name.clone()))
            .collect::<BTreeMap<_, _>>()
    });
    let listed = graphs.value.read();
    rsx! { PageFrame { icon: IconName::GitBranch, title: "Graphs", description: "Procedures agents saved as decision graphs: tool steps and the branches to take on each result. A run takes its steps without asking the model in between; every step is still checked and approved like a call the model made, and anything the graph did not plan for goes back to the model.",
        if let Some(report) = (graphs.failure)() { ErrorNotice { report, title: "Graphs unavailable".to_string() } }
        match listed.as_ref() {
            None => rsx! { Text { tone: TextTone::Muted, role: "status", "Loading graphs…" } },
            Some(list) if list.is_empty() => rsx! { EmptyState { title: rsx! { "No decision graphs" }, body: rsx! { "Graphs appear here when an agent saves one with graph_save, or when you save one with agent206 graph save." } } },
            Some(list) => rsx! {
                for (owner, graphs) in by_owner(list) {
                    PageSection { key: "{owner.key()}", title: owner_heading(&owner, &projects()),
                        for graph in graphs {
                            GraphCard { key: "{graph.name}", graph }
                        }
                    }
                }
            },
        }
    } }
}

/// Graphs grouped by owner, in the order the gateway listed them.
fn by_owner(list: &[GraphSummary]) -> Vec<(GraphOwner, Vec<GraphSummary>)> {
    let mut groups: Vec<(GraphOwner, Vec<GraphSummary>)> = Vec::new();
    for graph in list {
        match groups.iter_mut().find(|(owner, _)| *owner == graph.owner) {
            Some((_, graphs)) => graphs.push(graph.clone()),
            None => groups.push((graph.owner.clone(), vec![graph.clone()])),
        }
    }
    groups
}

/// One graph: what it is, how its runs went, and its controls.
#[component]
fn GraphCard(graph: GraphSummary) -> Element {
    let state = use_context::<State>();
    let mut open = use_signal(|| false);
    let owner = graph.owner.clone();
    let name = graph.name.clone();
    let enabled = graph.enabled;
    let counts = &graph.counts;
    rsx! { Card {
        CardHeader { CardTitle { "{graph.name}" } if !graph.description.is_empty() { CardSubtitle { "{graph.description}" } } }
        CardBody {
            Cluster {
                if graph.enabled { Badge { tone: BadgeTone::Accent, "Enabled" } } else { Badge { "Disabled" } }
                Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Revision {graph.revision}, {graph.nodes} nodes" }
                if let GraphOwner::Agent { agent } = &graph.owner {
                    LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::agent(agent).to_string(), "Open agent" }
                }
            }
            p { "{counts.completed} finished, {counts.handed_back} handed back, {counts.cancelled} cancelled" }
            if open() { GraphDetailView { owner: owner.clone(), name: name.clone() } }
        }
        CardFooter {
            Button { variant: ButtonVariant::Ghost, aria_expanded: open(), aria_label: "Steps and runs of {graph.name}", onclick: move |_| open.toggle(), if open() { "Hide steps and runs" } else { "Steps and runs" } }
            { let (owner, name) = (owner.clone(), name.clone()); rsx! {
                Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::SetGraphEnabled { owner: owner.clone(), name: name.clone(), enabled: !enabled }), if enabled { "Disable" } else { "Enable" } }
            } }
            { let (owner, name) = (owner.clone(), name.clone()); rsx! {
                Button { variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::DeleteGraph { owner: owner.clone(), name: name.clone() }), "Delete" }
            } }
        }
    } }
}

/// A graph's nodes and branches, then its latest runs, read from the
/// gateway and again whenever it records a change.
#[component]
fn GraphDetailView(owner: GraphOwner, name: String) -> Element {
    let detail: Fresh<GraphDetail> = use_fresh(
        true,
        move || Command::Graph {
            owner: owner.clone(),
            name: name.clone(),
        },
        decode_detail,
    );
    let shown = detail.value.read();
    rsx! { Stack {
        if let Some(report) = (detail.failure)() { ErrorNotice { report, title: "Graph unavailable".to_string() } }
        match shown.as_ref() {
            None => rsx! { Text { tone: TextTone::Muted, role: "status", "Loading the graph…" } },
            Some(detail) => rsx! {
                if !detail.graph.draft.inputs.is_empty() {
                    DescriptionList {
                        for input in detail.graph.draft.inputs.iter() {
                            DescriptionItem { key: "{input.name}", term: rsx! { "{input.name}" },
                                if input.required { "Required. " } "{input.description}"
                            }
                        }
                    }
                }
                Text { tone: TextTone::Muted, "Starts at {detail.graph.draft.start}." }
                Stack { tag: HtmlTag::Ol,
                    for (node_name, node) in detail.graph.draft.nodes.iter() {
                        li { key: "{node_name}",
                            strong { "{node_name}" } " "
                            match node {
                                Node::Tool { tool, arguments, .. } => rsx! {
                                    "runs " code { "{tool}" }
                                    pre { class: "a206-tool-output", "{serde_json::Value::Object(arguments.clone())}" }
                                    ul { for line in branch_lines(node) { li { "{line}" } } }
                                },
                                Node::Finish { result } => rsx! { "finishes with: " q { "{result}" } },
                                Node::HandBack { note } => rsx! { "hands back to the model: " q { "{note}" } },
                            }
                        }
                    }
                }
                Text { tone: TextTone::Muted, "The gateway keeps the latest {MAX_RUNS} runs of each graph, newest first." }
                if detail.runs.is_empty() { Text { tone: TextTone::Muted, "It has not run yet." } }
                Stack { tag: HtmlTag::Ul,
                    for run in detail.runs.iter() {
                        li { key: "{run.id}",
                            { let (tone, label) = outcome_badge(&run.outcome); rsx! {
                                Cluster {
                                    Badge { tone, "{label}" }
                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "revision {run.revision}" }
                                    if !run.path.is_empty() { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "{run.path.join(\" → \")}" } }
                                    LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::chat(run.thread).to_string(), "Conversation" }
                                }
                            } }
                        }
                    }
                }
            },
        }
    } }
}

#[cfg(test)]
pub(crate) mod tests;
