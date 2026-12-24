//! Decision graphs (docs/spec/graphs.md): a procedure an agent wrote down
//! once, as tool steps with their arguments and the branches to take on each
//! result, which the gateway walks without a model request between steps.
//! A graph carries no authority: every step is decided as a model's call to
//! that tool would be (GRF-021).
use crate::Id;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub mod words;

/// Most nodes a graph holds (GRF-003).
pub const MAX_NODES: usize = 32;
/// Most inputs a graph declares (GRF-003).
pub const MAX_INPUTS: usize = 16;
/// Most branches one tool node has (GRF-003).
pub const MAX_BRANCHES: usize = 8;
/// Most conditions one branch has.
pub const MAX_CONDITIONS: usize = 8;
/// Most captures one tool node declares (GRF-003).
pub const MAX_CAPTURES: usize = 4;
/// Longest pattern, in bytes (GRF-003).
pub const MAX_PATTERN: usize = 512;
/// Largest graph, encoded, in bytes (GRF-003).
pub const MAX_GRAPH_BYTES: usize = 64 * 1024;
/// Most graphs one owner keeps (GRF-003).
pub const MAX_GRAPHS: usize = 64;
/// Most steps one run takes before it hands back (GRF-003).
pub const MAX_STEPS: usize = 64;
/// Longest value a capture keeps, in bytes (GRF-025).
pub const MAX_CAPTURE_BYTES: usize = 256;
/// Longest input value, in bytes.
pub const MAX_INPUT_BYTES: usize = 4096;
/// Runs of one graph kept in its history (GRF-040).
pub const MAX_RUNS: usize = 50;
/// Longest name, in bytes (GRF-001).
pub const MAX_NAME: usize = 64;
/// Longest description, note or result text, in bytes.
pub const MAX_TEXT: usize = 4096;
/// The tool that runs a graph, which no graph step may name (GRF-028).
pub const RUN_TOOL: &str = "graph_run";

/// Whether `name` is a valid graph, node, input or capture name: lowercase
/// ASCII letters, digits and single hyphens or underscores between them, at
/// most [`MAX_NAME`] bytes (GRF-001).
pub fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_NAME
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
        && !matches!(bytes[bytes.len() - 1], b'-' | b'_')
        && !bytes
            .windows(2)
            .any(|pair| matches!(pair[0], b'-' | b'_') && matches!(pair[1], b'-' | b'_'))
}

/// Whose a graph is (GRF-010). A conversation sees only its own owner's.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum GraphOwner {
    /// The agent whose conversation (or helper) saved it.
    Agent { agent: String },
    /// A project, for its conversations that have no agent.
    Project { project: Id },
    /// The gateway, for conversations with neither.
    Gateway,
}
impl GraphOwner {
    /// The key the store files the owner's graphs under.
    pub fn key(&self) -> String {
        match self {
            Self::Agent { agent } => format!("agent:{agent}"),
            Self::Project { project } => format!("project:{project}"),
            Self::Gateway => "gateway".into(),
        }
    }
}

/// An input the caller of `graph_run` gives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

/// A value a tool node pulls out of its step's output with a pattern of
/// exactly one group (GRF-025).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub name: String,
    pub pattern: String,
}

/// One test on a step's result (GRF-004).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "if", deny_unknown_fields)]
pub enum Condition {
    /// The step succeeded.
    Succeeded,
    /// The step ran and failed (never a refusal: GRF-023).
    Failed,
    /// The step's output contains `text`.
    OutputContains { text: String },
    /// The step's output matches `pattern`.
    OutputMatches { pattern: String },
    /// The step's capture `name` found a value.
    Captured { name: String },
}

/// Where to go when every condition holds; no conditions always holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    #[serde(default)]
    pub when: Vec<Condition>,
    pub to: String,
}

/// One node of a graph (GRF-001).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum Node {
    /// Run `tool` with `arguments`, then take the first branch that holds.
    Tool {
        tool: String,
        #[serde(default)]
        arguments: Map<String, Value>,
        #[serde(default)]
        captures: Vec<Capture>,
        #[serde(default)]
        branches: Vec<Branch>,
        #[serde(default)]
        otherwise: Option<String>,
    },
    /// End the run, returning `result` to the model.
    Finish { result: String },
    /// End the run as handed back, with `note` for the model.
    HandBack { note: String },
}

/// What an author gives to save a graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphDraft {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub inputs: Vec<GraphInput>,
    pub start: String,
    pub nodes: BTreeMap<String, Node>,
}

/// Who saved a graph's current revision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum GraphAuthor {
    /// A model, in this conversation.
    Conversation { thread: Id },
    /// The user.
    User,
}

/// Runs of a graph by outcome, since it was first saved (GRF-040).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphCounts {
    #[serde(default)]
    pub completed: u64,
    #[serde(default)]
    pub handed_back: u64,
    #[serde(default)]
    pub cancelled: u64,
}

/// A stored graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Graph {
    /// Kept by every save that replaces the graph and new when a graph of
    /// that name is created again after a delete, so a run started before
    /// the delete never records itself on the new graph (GRF-040).
    pub id: crate::Id,
    pub owner: GraphOwner,
    #[serde(flatten)]
    pub draft: GraphDraft,
    /// Raised by each save (GRF-011).
    pub revision: u64,
    /// Only the user changes it (GRF-012).
    pub enabled: bool,
    pub author: GraphAuthor,
    /// When the current revision was saved, in Unix seconds.
    pub saved_at: u64,
    #[serde(default)]
    pub counts: GraphCounts,
}

/// A graph as a listing shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphSummary {
    pub owner: GraphOwner,
    pub name: String,
    pub description: String,
    pub revision: u64,
    pub enabled: bool,
    pub nodes: usize,
    pub saved_at: u64,
    pub counts: GraphCounts,
}
impl From<&Graph> for GraphSummary {
    fn from(graph: &Graph) -> Self {
        Self {
            owner: graph.owner.clone(),
            name: graph.draft.name.clone(),
            description: graph.draft.description.clone(),
            revision: graph.revision,
            enabled: graph.enabled,
            nodes: graph.draft.nodes.len(),
            saved_at: graph.saved_at,
            counts: graph.counts.clone(),
        }
    }
}

/// What a save may replace, so that no graph is replaced unseen (GRF-011).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Replaces {
    /// Whatever has the name.
    #[default]
    Any,
    /// Nothing: the name must be free.
    Nothing,
    /// This very graph, while it is at this revision. One made anew under
    /// its name is another.
    Graph { id: Id, revision: u64 },
}

/// A graph with its latest runs, newest first, as clients read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphDetail {
    pub graph: Graph,
    pub runs: Vec<GraphRun>,
}

/// Why a run handed back to the model (GRF-027).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum HandBack {
    /// No branch of `node` held and it has no `otherwise`.
    NoBranch { node: String },
    /// The step at `node` was denied, rejected or revoked (GRF-023).
    Refused { node: String },
    /// The tool `node` names is not offered to the conversation.
    Unavailable { node: String, tool: String },
    /// A placeholder of `node` had no value.
    NoValue { node: String, placeholder: String },
    /// The step at `node` did not fit in the conversation's storage.
    Room { node: String },
    /// The run took [`MAX_STEPS`] steps.
    StepLimit,
    /// The run's tool-call budget is spent.
    Budget,
    /// The graph reached hand-back node `node`.
    Node { node: String, note: String },
    /// The arguments of `node`, filled in, exceed what one call may send.
    TooLarge { node: String },
    /// A capture `node` would place in its arguments holds a character
    /// captures may not carry (GRF-024).
    Unsafe { node: String, placeholder: String },
    /// The user stopped permitting `graph_run` while the graph ran.
    Revoked,
}
impl std::fmt::Display for HandBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBranch { node } => write!(f, "no branch of `{node}` matched its result"),
            Self::Refused { node } => write!(f, "the step at `{node}` was refused"),
            Self::Unavailable { node, tool } => {
                write!(
                    f,
                    "`{node}` uses `{tool}`, which this conversation is not offered"
                )
            }
            Self::NoValue { node, placeholder } => {
                write!(
                    f,
                    "`{node}` needs {{{{{placeholder}}}}}, which has no value"
                )
            }
            Self::Room { node } => {
                write!(
                    f,
                    "the step at `{node}` did not fit in the conversation's storage"
                )
            }
            Self::StepLimit => write!(f, "the run took {MAX_STEPS} steps"),
            Self::Budget => write!(f, "the run's tool-call budget is spent"),
            Self::Node { node, note } => write!(f, "the graph handed back at `{node}`: {note}"),
            Self::TooLarge { node } => {
                write!(f, "the arguments of `{node}`, filled in, are too large")
            }
            Self::Unsafe { node, placeholder } => write!(
                f,
                "`{node}` needs {{{{{placeholder}}}}}, whose captured value holds characters a capture may not carry"
            ),
            Self::Revoked => write!(f, "the user stopped permitting `graph_run`"),
        }
    }
}

/// How a graph run ended (GRF-040).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum GraphOutcome {
    /// Still running.
    Running,
    /// It reached finish node `node`.
    Completed { node: String },
    /// It handed back to the model.
    HandedBack { why: HandBack },
    /// The conversation's run was cancelled, or the gateway restarted.
    Cancelled,
}

/// One run of a graph (GRF-040).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphRun {
    pub id: Id,
    pub thread: Id,
    pub revision: u64,
    /// When it started and ended, in Unix seconds.
    pub started_at: u64,
    #[serde(default)]
    pub ended_at: Option<u64>,
    pub outcome: GraphOutcome,
    /// Steps taken, in order, as node names.
    #[serde(default)]
    pub path: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_lowercase_words_joined_by_single_separators() {
        for good in ["build", "build-and-test", "step_2", "a"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in [
            "",
            "Build",
            "-a",
            "a-",
            "a--b",
            "a_-b",
            "2a",
            "a b",
            &"a".repeat(65),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_graph_round_trips_through_messagepack_and_json() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "build".to_string(),
            Node::Tool {
                tool: "execute_command".into(),
                arguments: serde_json::json!({"command": "cargo build -p {{input.crate}}"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                captures: vec![],
                branches: vec![Branch {
                    when: vec![Condition::Succeeded],
                    to: "done".into(),
                }],
                otherwise: None,
            },
        );
        nodes.insert(
            "done".into(),
            Node::Finish {
                result: "built".into(),
            },
        );
        let graph = Graph {
            id: crate::Id::nil(),
            owner: GraphOwner::Agent {
                agent: "coder".into(),
            },
            draft: GraphDraft {
                name: "build".into(),
                description: String::new(),
                inputs: vec![GraphInput {
                    name: "crate".into(),
                    description: String::new(),
                    required: true,
                }],
                start: "build".into(),
                nodes,
            },
            revision: 1,
            enabled: true,
            author: GraphAuthor::User,
            saved_at: 0,
            counts: GraphCounts::default(),
        };
        let packed = rmp_serde::to_vec_named(&graph).unwrap();
        assert_eq!(rmp_serde::from_slice::<Graph>(&packed).unwrap(), graph);
        let json = serde_json::to_string(&graph.draft).unwrap();
        assert_eq!(
            serde_json::from_str::<GraphDraft>(&json).unwrap(),
            graph.draft
        );
    }
}
