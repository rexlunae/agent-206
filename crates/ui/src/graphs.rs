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
    tone::badge_tone,
};
use a206_core::{
    Command, ErrorReport, Reply,
    graphs::{
        GraphDetail, GraphOwner, GraphSummary, MAX_RUNS, Node,
        words::{by_owner, counted, outcome, owner_heading, ways},
    },
};
use fc_dioxus::prelude::*;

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

/// Where a step goes next, one line per way.
fn way_lines(node: &Node) -> Vec<String> {
    ways(node)
        .into_iter()
        .map(|way| match way.to {
            Some(to) => format!("{}: {to}", way.when),
            None => format!("{}: hand back to the model", way.when),
        })
        .collect()
}

#[component]
pub(crate) fn Graphs() -> Element {
    let graphs: Fresh<Vec<GraphSummary>> =
        use_fresh(true, || Command::Graphs { owner: None }, decode_list);
    let projects = crate::use_snapshot(|snapshot| snapshot.projects.clone());
    let listed = graphs.value.read();
    rsx! { PageFrame { icon: IconName::GitBranch, title: "Graphs", description: "Procedures agents saved as decision graphs: tool steps and the branches to take on each result. A run takes its steps without asking the model in between; every step is still checked and approved like a call the model made, and anything the graph did not plan for goes back to the model.",
        if let Some(report) = (graphs.failure)() { ErrorNotice { report, title: "Graphs unavailable".to_string() } }
        match listed.as_ref() {
            None => rsx! { Text { tone: TextTone::Muted, role: "status", "Loading graphs…" } },
            Some(list) if list.is_empty() => rsx! { EmptyState { title: rsx! { "No decision graphs" }, body: rsx! { "Graphs appear here when an agent saves one with graph_save, or when you save one with agent206 graph save." } } },
            Some(list) => rsx! {
                for (owner, graphs) in by_owner(list) {
                    PageSection { key: "{owner.key()}", title: owner_heading(&owner, &projects(), None),
                        for graph in graphs {
                            GraphCard { key: "{graph.name}", graph }
                        }
                    }
                }
            },
        }
    } }
}

/// One graph: what it is, how its runs went, and its controls.
#[component]
fn GraphCard(graph: GraphSummary) -> Element {
    let state = use_context::<State>();
    let mut open = use_signal(|| false);
    let owner = graph.owner.clone();
    let name = graph.name.clone();
    let enabled = graph.enabled;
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
            p { {counted(&graph.counts)} }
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
                                    ul { for line in way_lines(node) { li { "{line}" } } }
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
                            { let (tone, label) = outcome(&run.outcome); let tone = badge_tone(tone); rsx! {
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
