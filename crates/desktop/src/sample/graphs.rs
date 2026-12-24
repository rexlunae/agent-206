//! The sample's decision graphs: one an agent saved, with a branch, a retry
//! and runs that ended in different ways, and one the user turned off.
use super::id;
use a206_core::graphs::{
    Graph, GraphAuthor, GraphCounts, GraphDetail, GraphDraft, GraphOutcome, GraphOwner, GraphRun,
    GraphSummary, HandBack,
};
use a206_core::{Command, Id, Reply, Snapshot};

const HOUR: u64 = 60 * 60;

fn draft(definition: serde_json::Value) -> GraphDraft {
    serde_json::from_value(definition).unwrap_or_else(super::broken)
}

fn check_and_fix() -> GraphDraft {
    draft(serde_json::json!({
        "name": "check-and-fix",
        "description": "Build a crate, run its tests, and put the formatting right when only that fails.",
        "inputs": [
            { "name": "crate", "description": "The crate to check", "required": true },
            { "name": "features", "description": "Its features to turn on" }
        ],
        "start": "build",
        "nodes": {
            "build": {
                "kind": "tool", "tool": "execute_command",
                "arguments": { "command": "cargo build -p {{input.crate}}" },
                "branches": [{ "when": [{ "if": "succeeded" }], "to": "test" }],
                "otherwise": "explain"
            },
            "test": {
                "kind": "tool", "tool": "execute_command",
                "arguments": { "command": "cargo test -p {{input.crate}}" },
                "captures": [{ "name": "failed", "pattern": "(\\d+) failed" }],
                "branches": [
                    { "when": [{ "if": "succeeded" }], "to": "format" },
                    { "when": [{ "if": "output_contains", "text": "timed out" }], "to": "test" }
                ],
                "otherwise": "explain"
            },
            "format": {
                "kind": "tool", "tool": "execute_command",
                "arguments": { "command": "cargo fmt --check" },
                "branches": [{ "when": [{ "if": "succeeded" }], "to": "done" }],
                "otherwise": "fix"
            },
            "fix": {
                "kind": "tool", "tool": "execute_command",
                "arguments": { "command": "cargo fmt" },
                "branches": [{ "when": [{ "if": "succeeded" }], "to": "build" }]
            },
            "done": { "kind": "finish", "result": "It builds and its tests pass." },
            "explain": { "kind": "hand_back", "note": "Find out why this failed: {{test.output}}" }
        }
    }))
}

fn changelog() -> GraphDraft {
    draft(serde_json::json!({
        "name": "changelog",
        "description": "Read what merged since the last tag.",
        "start": "log",
        "nodes": {
            "log": {
                "kind": "tool", "tool": "git_log", "arguments": {},
                "otherwise": "done"
            },
            "done": { "kind": "finish", "result": "{{log.output}}" }
        }
    }))
}

/// What the gateway answers about its graphs.
pub fn answers(snapshot: &Snapshot, now: u64) -> impl Fn(&Command) -> Option<Reply> + 'static {
    let thread = snapshot.threads[0].id;
    let run = |ago: u64, revision, outcome, path: &[&str]| GraphRun {
        id: id(),
        thread,
        revision,
        started_at: now - ago,
        ended_at: (outcome != GraphOutcome::Running).then_some(now - ago + 74),
        outcome,
        path: path.iter().map(|&step| step.to_owned()).collect(),
    };
    let done = GraphOutcome::Completed {
        node: "done".to_owned(),
    };
    let why = HandBack::Node {
        node: "explain".to_owned(),
        note: "Find out why this failed".to_owned(),
    };
    let runs = vec![
        run(40, 3, GraphOutcome::Running, &["build", "test"]),
        run(
            5 * HOUR,
            3,
            done.clone(),
            &["build", "test", "format", "fix", "build", "test", "format"],
        ),
        run(
            26 * HOUR,
            3,
            GraphOutcome::HandedBack { why },
            &["build", "test", "test"],
        ),
        run(49 * HOUR, 2, done, &["build", "test", "format"]),
    ];
    let graph = |owner, draft, revision, enabled, author| Graph {
        id: Id::new_v4(),
        owner,
        draft,
        revision,
        enabled,
        author,
        saved_at: now - 72 * HOUR,
        counts: GraphCounts::default(),
    };
    let mut checked = graph(
        GraphOwner::Agent {
            agent: "rae".to_owned(),
        },
        check_and_fix(),
        3,
        true,
        GraphAuthor::Conversation { thread },
    );
    checked.counts = GraphCounts {
        completed: 2,
        handed_back: 1,
        cancelled: 0,
    };
    let off = graph(
        GraphOwner::Gateway,
        changelog(),
        1,
        false,
        GraphAuthor::User,
    );
    let all = [
        GraphDetail {
            graph: checked,
            runs,
        },
        GraphDetail {
            graph: off,
            runs: vec![],
        },
    ];
    move |command| {
        Some(match command {
            Command::Graphs { owner } => Reply::Graphs(
                all.iter()
                    .map(|detail| &detail.graph)
                    .filter(|graph| owner.as_ref().is_none_or(|owner| *owner == graph.owner))
                    .map(GraphSummary::from)
                    .collect(),
            ),
            Command::Graph { owner, name } => {
                let mut all = all.iter();
                let detail = all.find(|detail| {
                    detail.graph.owner == *owner && detail.graph.draft.name == *name
                })?;
                Reply::Graph(Box::new(detail.clone()))
            }
            _ => return None,
        })
    }
}
