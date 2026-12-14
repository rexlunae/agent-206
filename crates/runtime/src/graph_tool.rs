//! Decision graph tools (docs/spec/graphs.md, GRF-050): a [`ToolHost`] that
//! lets a model save, list, read and delete the decision graphs of its
//! conversation's owner, and offers `graph_run`, which the native run engine
//! runs itself (GRF-020): each step is decided as a call of its own, so this
//! host never runs one.
use crate::{
    gateway::GraphDesk,
    schedule_tool::allow,
    tools::{MAX_OUTPUT, ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope, ToolSpec},
};
use a206_core::{
    ErrorKind, ErrorReport, ToolPermission,
    graphs::{GraphDetail, GraphDraft, GraphOutcome, MAX_STEPS, Node, RUN_TOOL},
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Saves a graph.
pub const SAVE: &str = "graph_save";
/// Lists the graphs.
pub const LIST: &str = "graph_list";
/// Shows one graph with its runs.
pub const SHOW: &str = "graph_show";
/// Deletes a graph.
pub const DELETE: &str = "graph_delete";
/// Runs a graph (run by the run engine, not this host).
pub const RUN: &str = RUN_TOOL;
/// Runs `graph_show` reports in full; the rest are counted.
pub const SHOWN_RUNS: usize = 10;

/// Why a graph tool call failed.
#[derive(Debug, thiserror::Error)]
pub enum GraphToolError {
    #[error("unknown graph tool `{0}`")]
    UnknownTool(String),
    #[error("unknown argument `{0}`")]
    Unknown(String),
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("`graph` is not a valid graph")]
    Draft(#[source] serde_json::Error),
    #[error("`{RUN_TOOL}` runs only in this application's own run engine")]
    NotNative,
    #[error("`runs` is a whole number from 0 to {SHOWN_RUNS}")]
    Runs,
    #[error("the graph has no node `{0}`")]
    Node(String),
}
impl crate::error::Classified for GraphToolError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::UnknownTool(_) | Self::Node(_) => ErrorKind::NotFound,
            Self::NotNative => ErrorKind::Unavailable,
            _ => ErrorKind::InvalidRequest,
        })
    }
}
fn fail(error: GraphToolError) -> ErrorReport {
    crate::error::report(&error)
}

/// Offers the graph tools.
pub struct GraphHost {
    desk: GraphDesk,
}

const GRAPH_DOC: &str = "A graph is a JSON object: `name` (lowercase words joined by `-` or `_`), `description`, `inputs` (a list of {name, description, required}), `start` (a node name) and `nodes` (an object from node name to node). A node is one of: {\"kind\": \"tool\", \"tool\": TOOL, \"arguments\": {...}, \"captures\": [{\"name\", \"pattern\"}], \"branches\": [{\"when\": [CONDITION...], \"to\": NODE}], \"otherwise\": NODE}; {\"kind\": \"finish\", \"result\": TEXT}; {\"kind\": \"hand_back\", \"note\": TEXT}. A condition is {\"if\": \"succeeded\"}, {\"if\": \"failed\"}, {\"if\": \"output_contains\", \"text\": T}, {\"if\": \"output_matches\", \"pattern\": REGEX} or {\"if\": \"captured\", \"name\": CAPTURE}; a branch is taken when all its conditions hold, the first such branch wins, then `otherwise`, else the run hands back to you. Strings in `arguments` may use {{input.NAME}} and {{NODE.CAPTURE}}; a finish result may also use {{NODE.output}}. A capture is a regex with exactly one group, matched against a successful step's output. A step's output never goes into later arguments except through a capture.";

impl GraphHost {
    pub fn new(desk: GraphDesk) -> Self {
        Self { desk }
    }

    pub fn specs() -> Vec<ToolSpec> {
        let spec = |name: &str, description: String, parameters: Value| ToolSpec {
            name: name.into(),
            description,
            parameters,
            capabilities: BTreeSet::new(),
            permission: if matches!(name, SAVE | DELETE) {
                ToolPermission::Ask
            } else {
                ToolPermission::Allow
            },
            // Listings and graphs are one JSON value, useless cut.
            whole_output: matches!(name, LIST | SHOW),
            // Saving and deleting change stored graphs. `graph_run` changes
            // nothing itself: each step is decided on its own (GRF-020).
            side_effects: matches!(name, SAVE | DELETE),
            waits_for_user: false,
        };
        let named = json!({
            "type": "object",
            "properties": {"name": {"type": "string", "description": "The graph's name."}},
            "required": ["name"],
            "additionalProperties": false
        });
        vec![
            spec(
                SAVE,
                format!(
                    "Save a decision graph: a procedure you repeat, written once as tool steps and the branches to take on each result, so `{RUN}` can run it later without asking you between steps. Saving under an existing name replaces that graph. {GRAPH_DOC}"
                ),
                json!({
                    "type": "object",
                    "properties": {"graph": {"type": "object", "description": "The graph, as described above."}},
                    "required": ["graph"],
                    "additionalProperties": false
                }),
            ),
            spec(
                LIST,
                "List your saved decision graphs with their inputs' count, revision, whether the user disabled them, and how their runs ended.".into(),
                json!({"type": "object", "properties": {}, "additionalProperties": false}),
            ),
            spec(
                SHOW,
                format!("Show one of your decision graphs in full, with its latest runs (up to {SHOWN_RUNS}) and where any handed back, so you can fix a graph that keeps handing back. A graph too large to show whole lists its nodes; ask for one with `node`."),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "The graph's name."},
                        "node": {"type": "string", "description": "Show only this node."},
                        "runs": {"type": "integer", "description": "How many of the latest runs to show, 0 to 10 (default 10)."}
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            ),
            spec(DELETE, "Delete one of your decision graphs and its run history.".into(), named),
            spec(
                RUN,
                format!(
                    "Run one of your saved decision graphs. Its steps run one after another without asking you in between; each is still checked and approved like a call you made. You get the finish result, or, when something happens the graph did not plan for, where and why it handed back with the steps so far, and you continue from there. At most {MAX_STEPS} steps run."
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "The graph's name."},
                        "inputs": {"type": "object", "description": "The graph's inputs by name: strings, numbers or booleans."}
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            ),
        ]
    }

    fn run(&self, scope: &ToolScope, request: &ToolRequest) -> Result<Value, ErrorReport> {
        let args = &request.arguments;
        let report = |error: crate::gateway::GatewayError| crate::error::report(&error);
        let name = |args: &Map<String, Value>| {
            args.get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| fail(GraphToolError::Missing("name")))
        };
        match request.name.as_str() {
            SAVE => {
                allow(args, &["graph"])?;
                let graph = args
                    .get("graph")
                    .cloned()
                    .ok_or_else(|| fail(GraphToolError::Missing("graph")))?;
                let draft: GraphDraft =
                    serde_json::from_value(graph).map_err(|e| fail(GraphToolError::Draft(e)))?;
                let saved = self.desk.save(scope.thread, draft).map_err(report)?;
                Ok(json!({
                    "saved": saved.draft.name,
                    "revision": saved.revision,
                    "enabled": saved.enabled,
                }))
            }
            LIST => {
                allow(args, &[])?;
                let graphs = self.desk.list(scope.thread).map_err(report)?;
                Ok(Value::Array(
                    graphs
                        .iter()
                        .map(|graph| {
                            json!({
                                "name": graph.name,
                                "description": graph.description,
                                "revision": graph.revision,
                                "enabled": graph.enabled,
                                "nodes": graph.nodes,
                                "runs": {
                                    "completed": graph.counts.completed,
                                    "handed_back": graph.counts.handed_back,
                                    "cancelled": graph.counts.cancelled,
                                },
                            })
                        })
                        .collect(),
                ))
            }
            SHOW => {
                allow(args, &["name", "node", "runs"])?;
                let detail = self.desk.show(scope.thread, &name(args)?).map_err(report)?;
                let runs = match args.get("runs") {
                    None | Some(Value::Null) => SHOWN_RUNS,
                    Some(value) => value
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|n| *n <= SHOWN_RUNS)
                        .ok_or_else(|| fail(GraphToolError::Runs))?,
                };
                match args.get("node") {
                    None | Some(Value::Null) => Ok(show(&detail, runs)),
                    Some(Value::String(node)) => {
                        let found = detail
                            .graph
                            .draft
                            .nodes
                            .get(node)
                            .ok_or_else(|| fail(GraphToolError::Node(node.clone())))?;
                        Ok(show_node(node, found))
                    }
                    Some(_) => Err(fail(GraphToolError::Missing("node"))),
                }
            }
            DELETE => {
                allow(args, &["name"])?;
                let name = name(args)?;
                self.desk.delete(scope.thread, &name).map_err(report)?;
                Ok(json!({"deleted": name}))
            }
            RUN => Err(fail(GraphToolError::NotNative)),
            other => Err(fail(GraphToolError::UnknownTool(other.into()))),
        }
    }
}

/// Whether `value` fits whole in a tool result.
fn fits(value: &Value) -> bool {
    value.to_string().len() <= MAX_OUTPUT
}

/// One node as `graph_show` reports it with `node`; a node too large to
/// show whole loses its arguments.
fn show_node(name: &str, node: &Node) -> Value {
    let value = json!({"node": name, "definition": node});
    if fits(&value) {
        return value;
    }
    let mut cut = node.clone();
    if let Node::Tool { arguments, .. } = &mut cut {
        arguments.clear();
    }
    json!({
        "node": name,
        "definition": cut,
        "note": "The node's arguments are too large to show.",
    })
}

/// A graph as `graph_show` reports it, with at most `shown` runs. A graph
/// too large to show whole (GRF-050) drops runs first, then shows its
/// nodes by name and kind only.
fn show(detail: &GraphDetail, shown: usize) -> Value {
    let mut shown = shown.min(SHOWN_RUNS);
    loop {
        let value = show_with(detail, shown, true);
        if fits(&value) {
            return value;
        }
        if shown == 0 {
            return show_with(detail, 0, false);
        }
        shown /= 2;
    }
}

fn show_with(detail: &GraphDetail, shown: usize, whole: bool) -> Value {
    let graph = &detail.graph;
    let runs: Vec<Value> = detail
        .runs
        .iter()
        .take(shown)
        .map(|run| {
            let (outcome, why) = match &run.outcome {
                GraphOutcome::Running => ("running", None),
                GraphOutcome::Completed { .. } => ("completed", None),
                GraphOutcome::HandedBack { why } => ("handed_back", Some(why.to_string())),
                GraphOutcome::Cancelled => ("cancelled", None),
            };
            json!({
                "revision": run.revision,
                "outcome": outcome,
                "why": why,
                "path": run.path,
            })
        })
        .collect();
    let tools: BTreeSet<&str> = graph
        .draft
        .nodes
        .values()
        .filter_map(|node| match node {
            Node::Tool { tool, .. } => Some(tool.as_str()),
            _ => None,
        })
        .collect();
    let definition = if whole {
        serde_json::to_value(&graph.draft).unwrap_or(Value::Null)
    } else {
        let nodes: Map<String, Value> = graph
            .draft
            .nodes
            .iter()
            .map(|(name, node)| {
                let kind = match node {
                    Node::Tool { tool, .. } => json!({"kind": "tool", "tool": tool}),
                    Node::Finish { .. } => json!({"kind": "finish"}),
                    Node::HandBack { .. } => json!({"kind": "hand_back"}),
                };
                (name.clone(), kind)
            })
            .collect();
        json!({
            "name": graph.draft.name,
            "description": graph.draft.description,
            "inputs": graph.draft.inputs.iter().map(|i| &i.name).collect::<Vec<_>>(),
            "start": graph.draft.start,
            "nodes": nodes,
            "note": "Too large to show whole: ask for one node at a time with `node`.",
        })
    };
    json!({
        "graph": definition,
        "revision": graph.revision,
        "enabled": graph.enabled,
        "tools": tools,
        "runs": {
            "completed": graph.counts.completed,
            "handed_back": graph.counts.handed_back,
            "cancelled": graph.counts.cancelled,
            "latest": runs,
        },
    })
}

impl ToolHost for GraphHost {
    fn list<'a>(&'a self, _scope: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async move {
            ToolListing {
                tools: Self::specs(),
                unavailable: vec![],
            }
        })
    }
    fn call<'a>(
        &'a self,
        scope: &'a ToolScope,
        request: ToolRequest,
    ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>> {
        Box::pin(async move {
            self.run(scope, &request).map(|value| ToolOutput {
                text: value.to_string(),
                is_error: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{
        Id,
        graphs::{Graph, GraphAuthor, GraphCounts, GraphOwner, GraphRun, HandBack},
    };

    fn detail(text: usize, notes: usize) -> GraphDetail {
        let draft: GraphDraft = serde_json::from_value(json!({
            "name": "big",
            "start": "step",
            "nodes": {
                "step": {"kind": "tool", "tool": "t", "arguments": {"value": "x".repeat(text)}, "otherwise": "done"},
                "done": {"kind": "finish", "result": "ok"}
            }
        }))
        .unwrap();
        let runs = (0..SHOWN_RUNS)
            .map(|_| GraphRun {
                id: Id::new_v4(),
                thread: Id::new_v4(),
                revision: 1,
                started_at: 0,
                ended_at: Some(1),
                outcome: GraphOutcome::HandedBack {
                    why: HandBack::Node {
                        node: "done".into(),
                        note: "n".repeat(notes),
                    },
                },
                path: vec!["step".into()],
            })
            .collect();
        GraphDetail {
            graph: Graph {
                id: Id::new_v4(),
                owner: GraphOwner::Gateway,
                draft,
                revision: 1,
                enabled: true,
                author: GraphAuthor::User,
                saved_at: 0,
                counts: GraphCounts::default(),
            },
            runs,
        }
    }

    #[test]
    fn graph_show_fits_a_tool_result() {
        let small = show(&detail(10, 10), SHOWN_RUNS);
        assert_eq!(
            small["runs"]["latest"].as_array().unwrap().len(),
            SHOWN_RUNS
        );
        assert_eq!(
            show(&detail(10, 10), 2)["runs"]["latest"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        // Long notes: fewer runs, the whole definition.
        let noted = show(&detail(10, 8 * 1024), SHOWN_RUNS);
        assert!(fits(&noted));
        assert!(noted["runs"]["latest"].as_array().unwrap().len() < SHOWN_RUNS);
        assert!(noted["graph"]["nodes"]["step"]["arguments"].is_object());
        // A definition too large: node names only, and one node on request.
        let large = detail(MAX_OUTPUT, 10);
        let shown = show(&large, SHOWN_RUNS);
        assert!(fits(&shown));
        assert_eq!(shown["graph"]["nodes"]["step"]["tool"], "t");
        assert!(shown["graph"]["note"].is_string());
        let node = show_node("step", &large.graph.draft.nodes["step"]);
        assert!(fits(&node));
        assert!(node["note"].is_string());
    }
}
