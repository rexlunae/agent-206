use super::*;
use crate::route::tests::Live;
use a206_core::graphs::{
    Graph, GraphAuthor, GraphCounts, GraphDraft, GraphOutcome, GraphRun, HandBack,
};
use uuid::Uuid;

/// A coder's build-and-test graph that ran twice: once to its finish, once
/// handing back at `build`.
pub(crate) fn detail(thread: Uuid) -> GraphDetail {
    let draft: GraphDraft = serde_json::from_value(serde_json::json!({
        "name": "build-and-test",
        "description": "Build the crate, then run its tests.",
        "inputs": [{"name": "crate", "description": "The crate to build.", "required": true}],
        "start": "build",
        "nodes": {
            "build": {
                "kind": "tool", "tool": "execute_command",
                "arguments": {"command": "cargo build -p {{input.crate}}"},
                "branches": [{"when": [{"if": "succeeded"}], "to": "test"}]
            },
            "test": {
                "kind": "tool", "tool": "execute_command",
                "arguments": {"command": "cargo test -p {{input.crate}}"},
                "branches": [{"when": [{"if": "output_contains", "text": "0 failed"}], "to": "done"}]
            },
            "done": {"kind": "finish", "result": "{{test.output}}"}
        }
    }))
    .expect("a valid graph");
    let run = |outcome, path: &[&str]| GraphRun {
        id: Uuid::new_v4(),
        thread,
        revision: 2,
        started_at: 1,
        ended_at: Some(2),
        outcome,
        path: path.iter().map(|n| n.to_string()).collect(),
    };
    GraphDetail {
        graph: Graph {
            id: a206_core::Id::nil(),
            owner: GraphOwner::Agent {
                agent: "rae".into(),
            },
            draft,
            revision: 2,
            enabled: true,
            author: GraphAuthor::Conversation { thread },
            saved_at: 1,
            counts: GraphCounts {
                completed: 1,
                handed_back: 1,
                cancelled: 0,
            },
        },
        runs: vec![
            run(
                GraphOutcome::HandedBack {
                    why: HandBack::NoBranch {
                        node: "build".into(),
                    },
                },
                &["build"],
            ),
            run(
                GraphOutcome::Completed {
                    node: "done".into(),
                },
                &["build", "test"],
            ),
        ],
    }
}

/// The gateway's answers: the coder's graph, and a disabled gateway one.
pub(crate) fn answer(command: &Command, thread: Uuid) -> Option<Reply> {
    let detail = detail(thread);
    match command {
        Command::Graphs { owner: None } => {
            let mut other = GraphSummary::from(&detail.graph);
            other.owner = GraphOwner::Gateway;
            other.name = "tidy-branches".into();
            other.description = String::new();
            other.enabled = false;
            Some(Reply::Graphs(vec![
                GraphSummary::from(&detail.graph),
                other,
            ]))
        }
        Command::Graph { name, .. } if name == "build-and-test" => {
            Some(Reply::Graph(Box::new(detail)))
        }
        _ => None,
    }
}

/// GRF-060: graphs show by owner with their state and run counts; opening
/// one shows its steps, branches and runs with how each ended.
#[test]
fn graphs_show_by_owner_with_their_steps_and_runs() {
    let (snapshot, _) = crate::agents::tests::staffed();
    let thread = Uuid::new_v4();
    let mut app = Live::app_answering("/graphs", snapshot, move |command| answer(command, thread));
    app.work();
    let html = app.html();
    for shown in [
        "Agent rae",
        "Conversations without an agent or project",
        "build-and-test",
        "Build the crate, then run its tests.",
        "tidy-branches",
        "Disabled",
        "Revision 2, 3 nodes",
        "1 finished, 1 handed back",
    ] {
        assert!(html.contains(shown), "{shown} missing: {html}");
    }
    assert!(!html.contains("cargo build"), "steps show only when asked");

    app.click_named("Steps and runs of build-and-test");
    app.work();
    let html = app.html();
    for shown in [
        "Starts at build.",
        "execute_command",
        "cargo build -p {{input.crate}}",
        "if it succeeded: test",
        "if its output contains “0 failed”: done",
        "otherwise: hand back to the model",
        "finishes with:",
        "Handed back: no branch of `build` matched its result",
        "Finished at done",
        "build → test",
    ] {
        assert!(html.contains(shown), "{shown} missing: {html}");
    }
}
