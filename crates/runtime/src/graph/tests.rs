use super::*;
use a206_core::graphs::{Branch, GraphInput};
use serde_json::json;

fn tool(tool: &str, arguments: Value, branches: Vec<Branch>, otherwise: Option<&str>) -> Node {
    Node::Tool {
        tool: tool.into(),
        arguments: arguments.as_object().cloned().unwrap_or_default(),
        captures: vec![],
        branches,
        otherwise: otherwise.map(str::to_owned),
    }
}

fn branch(when: Vec<Condition>, to: &str) -> Branch {
    Branch {
        when,
        to: to.into(),
    }
}

/// Build, then test on success; hand back otherwise.
fn draft() -> GraphDraft {
    let mut nodes = BTreeMap::new();
    nodes.insert(
        "build".into(),
        tool(
            "execute_command",
            json!({"command": "cargo build -p {{input.crate}}"}),
            vec![branch(vec![Condition::Succeeded], "test")],
            Some("stuck"),
        ),
    );
    let Node::Tool { captures, .. } = nodes.get_mut("build").unwrap() else {
        unreachable!()
    };
    captures.push(Capture {
        name: "seconds".into(),
        pattern: r"in (\d+)s".into(),
    });
    nodes.insert(
        "test".into(),
        tool(
            "execute_command",
            json!({"command": "cargo test -p {{input.crate}} # {{build.seconds}}"}),
            vec![],
            Some("done"),
        ),
    );
    nodes.insert(
        "done".into(),
        Node::Finish {
            result: "tests: {{test.output}}".into(),
        },
    );
    nodes.insert(
        "stuck".into(),
        Node::HandBack {
            note: "build broke".into(),
        },
    );
    GraphDraft {
        name: "build-and-test".into(),
        description: "Build a crate, then test it.".into(),
        inputs: vec![GraphInput {
            name: "crate".into(),
            description: String::new(),
            required: true,
        }],
        start: "build".into(),
        nodes,
    }
}

fn set_arguments(draft: &mut GraphDraft, node: &str, arguments: Value) {
    if let Some(Node::Tool { arguments: a, .. }) = draft.nodes.get_mut(node) {
        *a = arguments.as_object().cloned().unwrap_or_default();
    }
}

#[test]
fn a_well_formed_graph_is_accepted() {
    validate(&draft()).unwrap();
}

#[test]
fn a_step_output_never_reaches_later_arguments_except_through_a_capture() {
    let mut graph = draft();
    set_arguments(
        &mut graph,
        "test",
        json!({"command": "echo {{build.output}}"}),
    );
    let error = validate(&graph).unwrap_err();
    assert!(
        matches!(&error, GraphError::Placeholder { placeholder, .. } if placeholder == "build.output"),
        "{error:?}"
    );
    assert!(error.to_string().contains("through a capture"));
}

#[test]
fn placeholders_must_name_declared_inputs_and_captures() {
    for bad in [
        "{{input.other}}",
        "{{build.missing}}",
        "{{nowhere.seconds}}",
    ] {
        let mut graph = draft();
        set_arguments(&mut graph, "test", json!({"command": bad}));
        assert!(
            matches!(validate(&graph), Err(GraphError::Placeholder { .. })),
            "{bad}"
        );
    }
    // Nested values are checked too.
    let mut graph = draft();
    set_arguments(
        &mut graph,
        "test",
        json!({"env": [{"x": "{{input.nope}}"}]}),
    );
    assert!(matches!(
        validate(&graph),
        Err(GraphError::Placeholder { .. })
    ));
}

#[test]
fn targets_reachability_nesting_and_patterns_are_checked() {
    let mut graph = draft();
    graph.start = "missing".into();
    assert!(matches!(validate(&graph), Err(GraphError::Target(_))));

    let mut graph = draft();
    graph.nodes.insert(
        "lost".into(),
        Node::Finish {
            result: String::new(),
        },
    );
    assert!(matches!(validate(&graph), Err(GraphError::Unreachable(n)) if n == "lost"));

    let mut graph = draft();
    if let Some(Node::Tool { tool, .. }) = graph.nodes.get_mut("test") {
        *tool = RUN_TOOL.into();
    }
    assert!(matches!(validate(&graph), Err(GraphError::Nested { .. })));

    let mut graph = draft();
    if let Some(Node::Tool { captures, .. }) = graph.nodes.get_mut("build") {
        captures[0].pattern = r"(\d+) (\d+)".into();
    }
    assert!(matches!(validate(&graph), Err(GraphError::Groups { .. })));

    let mut graph = draft();
    if let Some(Node::Tool { branches, .. }) = graph.nodes.get_mut("build") {
        branches.push(branch(
            vec![Condition::OutputMatches {
                pattern: "(".into(),
            }],
            "done",
        ));
    }
    assert!(matches!(validate(&graph), Err(GraphError::Pattern { .. })));

    let mut graph = draft();
    graph.name = "Bad Name".into();
    assert!(matches!(validate(&graph), Err(GraphError::Name(_))));
}

#[test]
fn inputs_are_checked_against_the_declaration() {
    let graph = draft();
    let given = |value: Value| value.as_object().cloned().unwrap_or_default();
    assert!(matches!(
        inputs(&graph, &given(json!({}))),
        Err(GraphError::MissingInput(n)) if n == "crate"
    ));
    assert!(matches!(
        inputs(&graph, &given(json!({"crate": "a", "extra": "b"}))),
        Err(GraphError::UnknownInput(_))
    ));
    assert!(matches!(
        inputs(&graph, &given(json!({"crate": ["a"]}))),
        Err(GraphError::InputValue(_))
    ));
    let values = inputs(&graph, &given(json!({"crate": 7}))).unwrap();
    assert_eq!(values["crate"], "7");
}

#[test]
fn substitution_fills_every_string_and_stops_at_the_first_missing_value() {
    let arguments =
        json!({"command": "run {{input.a}} {{step.b}}", "n": 3, "list": ["{{input.a}}"]});
    let value = |p: &Placeholder| match (p.scope.as_str(), p.name.as_str()) {
        ("input", "a") => Some("x".to_string()),
        _ => None,
    };
    let missing = fill_arguments(arguments.as_object().unwrap(), &value).unwrap_err();
    assert_eq!(missing.text(), "step.b");
    let all = |p: &Placeholder| Some(format!("<{}>", p.text()));
    let filled = fill_arguments(arguments.as_object().unwrap(), &all).unwrap();
    assert_eq!(
        Value::Object(filled),
        json!({"command": "run <input.a> <step.b>", "n": 3, "list": ["<input.a>"]})
    );
    // Text that only looks like a placeholder stays.
    assert_eq!(
        substitute("{{ not one }} {x}", &all).unwrap(),
        "{{ not one }} {x}"
    );
}

#[test]
fn captures_come_only_from_successful_steps_and_are_bounded() {
    let captures = vec![
        Capture {
            name: "sha".into(),
            pattern: r"commit ([0-9a-f]+)".into(),
        },
        Capture {
            name: "long".into(),
            pattern: r"long=(\w+)".into(),
        },
    ];
    let output = format!("commit abc123\nlong={}", "x".repeat(MAX_CAPTURE_BYTES + 1));
    let found = capture(&captures, ToolCallState::Succeeded, &output);
    assert_eq!(found.get("sha").map(String::as_str), Some("abc123"));
    assert!(!found.contains_key("long"));
    assert!(capture(&captures, ToolCallState::Failed, &output).is_empty());
}

#[test]
fn conditions_all_hold_or_the_branch_is_not_taken() {
    let captured = BTreeMap::from([("sha".to_string(), "abc".to_string())]);
    let result = StepResult {
        state: ToolCallState::Succeeded,
        output: "3 passed; 0 failed",
        captured: &captured,
    };
    assert!(holds(&[], &result));
    assert!(holds(
        &[
            Condition::Succeeded,
            Condition::OutputContains {
                text: "0 failed".into()
            },
            Condition::OutputMatches {
                pattern: r"\d+ passed".into()
            },
            Condition::Captured { name: "sha".into() },
        ],
        &result
    ));
    assert!(!holds(&[Condition::Succeeded, Condition::Failed], &result));
    assert!(!holds(
        &[Condition::Captured {
            name: "other".into()
        }],
        &result
    ));
}

#[test]
fn input_is_reserved_as_a_node_name() {
    let mut draft = draft();
    let build = draft.nodes.remove("build").unwrap();
    draft.nodes.insert("input".into(), build);
    draft.start = "input".into();
    assert!(matches!(validate(&draft), Err(GraphError::Reserved)));
}

#[test]
fn only_plain_captures_go_into_arguments() {
    for safe in [
        "abc123",
        "v1.2.3",
        "feature/x-y_z",
        "user@host:22",
        "a=b,c%20",
    ] {
        assert!(safe_capture(safe), "{safe}");
    }
    for unsafe_value in [
        "main; touch x",
        "$(id)",
        "`id`",
        "a b",
        "a'b",
        "a\"b",
        "a\nb",
        "~/x",
        "--upload-pack=x",
        "a|b",
        "a&b",
        "a>b",
        "*",
    ] {
        assert!(!safe_capture(unsafe_value), "{unsafe_value}");
    }
}

#[test]
fn graph_errors_are_classified_as_invalid_requests() {
    let report = crate::error::report(&GraphError::Reserved);
    assert_eq!(report.kind, ErrorKind::InvalidRequest);
    let report = crate::error::report(&crate::graph_tool::GraphToolError::Node("x".into()));
    assert_eq!(report.kind, ErrorKind::NotFound);
}
