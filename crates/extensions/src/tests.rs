//! Real WASM execution: the bundled guest and hand-written adversarial modules.
use super::*;
use crate::abi::*;
use std::collections::BTreeMap;

/// A host that answers from a closure and records every request.
struct Mock<F> {
    answer: F,
    seen: std::rc::Rc<std::cell::RefCell<Vec<HostRequest>>>,
}
impl<F: FnMut(&HostRequest) -> HostReply + 'static> HostBridge for Mock<F> {
    fn call(&mut self, request: HostRequest) -> Result<HostReply, BridgeError> {
        let reply = (self.answer)(&request);
        self.seen.borrow_mut().push(request);
        Ok(reply)
    }
}
fn mock<F: FnMut(&HostRequest) -> HostReply + 'static>(
    answer: F,
) -> (Mock<F>, std::rc::Rc<std::cell::RefCell<Vec<HostRequest>>>) {
    let seen = std::rc::Rc::default();
    (
        Mock {
            answer,
            seen: std::rc::Rc::clone(&seen),
        },
        seen,
    )
}

fn workspace() -> Builtin {
    builtin("agent206.workspace").unwrap().unwrap()
}
fn tool(name: &str, args: &[(&str, Value)]) -> Invocation {
    Invocation {
        abi: ABI,
        call: Call::Tool {
            name: name.into(),
            args: args
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        },
    }
}
fn panel(event: Option<&str>) -> Invocation {
    Invocation {
        abi: ABI,
        call: Call::Panel {
            id: "overview".into(),
            event: event.map(|element| UiEvent {
                element: element.into(),
            }),
        },
    }
}
fn entry(name: &str, kind: EntryKind) -> DirEntry {
    DirEntry {
        name: name.into(),
        kind,
        size: (kind == EntryKind::File).then_some(name.len() as u64),
    }
}
/// A unique name, so assertions cannot pass on fixed strings in the guest.
fn unique(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{prefix}{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[test]
fn bundled_tool_lists_through_host_calls() {
    let (dir, file) = (unique("dir"), unique("file"));
    let entries = vec![
        entry(&file, EntryKind::File),
        entry(&dir, EntryKind::Directory),
    ];
    let (bridge, seen) = mock(move |_| HostReply::Directory(entries.clone()));
    let (outcome, _) = engine::run(
        workspace().wasm,
        &tool("list_directory", &[("path", Value::Str(dir.clone()))]),
        Limits::default(),
        bridge,
    );
    let outcome = outcome.unwrap();
    let Outcome::Tool(output) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    // Directories sort first; files carry the size the host reported.
    assert_eq!(
        output.text,
        format!("{dir}/\n{file} ({} bytes)", file.len())
    );
    assert_eq!(
        *seen.borrow(),
        vec![HostRequest::ListDirectory { path: dir }]
    );
}

#[test]
fn host_denials_reach_the_guest_as_typed_failures() {
    let message = unique("denied");
    let failure = HostFailure {
        code: HostErrorCode::Denied,
        message: message.clone(),
    };
    let (bridge, _) = mock(move |_| HostReply::Failed(failure.clone()));
    let (outcome, _) = engine::run(
        workspace().wasm,
        &tool("read_text_file", &[("path", Value::Str("a".into()))]),
        Limits::default(),
        bridge,
    );
    let outcome = outcome.unwrap();
    assert_eq!(
        outcome,
        Outcome::Failed(GuestError::new("denied", message.clone()))
    );
}

#[test]
fn panel_events_update_extension_state() {
    let hidden = format!(".{}", unique("hidden"));
    let mut state: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let listed = hidden.clone();
    let (bridge, seen) = mock(move |request| match request {
        HostRequest::StateGet { key } => HostReply::State(state.get(key).cloned().map(Into::into)),
        HostRequest::StatePut { key, value } => {
            match value {
                Some(value) => state.insert(key.clone(), value.to_vec()),
                None => state.remove(key),
            };
            HostReply::Done
        }
        HostRequest::ListDirectory { .. } => {
            HostReply::Directory(vec![entry(&listed, EntryKind::File)])
        }
        _ => HostReply::Failed(HostFailure {
            code: HostErrorCode::Unsupported,
            message: String::new(),
        }),
    });
    let (outcome, _) = engine::run(
        workspace().wasm,
        &panel(Some("toggle-hidden")),
        Limits::default(),
        bridge,
    );
    let outcome = outcome.unwrap();
    let Outcome::Panel(view) = outcome else {
        panic!("expected a panel, got {outcome:?}");
    };
    assert!(view.nodes.iter().any(
        |node| matches!(node, Node::List { items } if items.iter().any(|i| i.starts_with(&hidden)))
    ));
    assert!(view.nodes.contains(&Node::Button {
        id: "toggle-hidden".into(),
        label: "Hide hidden entries".into()
    }));
    assert!(
        seen.borrow()
            .iter()
            .any(|request| matches!(request, HostRequest::StatePut { value: Some(_), .. }))
    );
}

#[test]
fn a_toggle_that_cannot_be_shown_is_not_saved() {
    let message = unique("denied");
    let (bridge, seen) = mock(move |request| match request {
        HostRequest::StateGet { .. } => HostReply::State(None),
        _ => HostReply::Failed(HostFailure {
            code: HostErrorCode::Denied,
            message: message.clone(),
        }),
    });
    let (outcome, _) = engine::run(
        workspace().wasm,
        &panel(Some("toggle-hidden")),
        Limits::default(),
        bridge,
    );
    assert!(matches!(outcome, Ok(Outcome::Failed(_))), "{outcome:?}");
    assert!(
        !seen
            .borrow()
            .iter()
            .any(|request| matches!(request, HostRequest::StatePut { .. }))
    );
}

#[test]
fn long_files_are_cut_to_fit_the_outcome_limit() {
    let limits = Limits::default();
    let line = format!("{}\n", unique("é"));
    let body = line.repeat(limits.output_bytes / line.len() + 1);
    let size = body.len();
    let (bridge, _) = mock(move |_| HostReply::File(body.clone().into_bytes().into()));
    let (outcome, _) = engine::run(
        workspace().wasm,
        &tool("read_text_file", &[("path", Value::Str("a".into()))]),
        limits,
        bridge,
    );
    let outcome = outcome.unwrap();
    let Outcome::Tool(output) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.starts_with(&line));
    assert!(output.text.len() < size);
    assert!(output.text.ends_with(&format!("of {size} bytes]")));
}

#[test]
fn write_tool_creates_parents_then_writes() {
    let (dir, file, text) = (unique("dir"), unique("file"), unique("text"));
    let path = format!("{dir}/{file}");
    let (bridge, seen) = mock(|_| HostReply::Done);
    let (outcome, _) = engine::run(
        workspace().wasm,
        &tool(
            "write_text_file",
            &[
                ("path", Value::Str(path.clone())),
                ("text", Value::Str(text.clone())),
            ],
        ),
        Limits::default(),
        bridge,
    );
    assert!(matches!(outcome, Ok(Outcome::Tool(_))), "{outcome:?}");
    assert_eq!(
        *seen.borrow(),
        vec![
            HostRequest::CreateDirectory { path: dir },
            HostRequest::WriteFile {
                path,
                contents: text.into_bytes().into(),
                overwrite: false,
            },
        ]
    );
}

#[test]
fn search_tool_reports_matches_and_truncation() {
    let (path, text, query) = (unique("src/f"), unique("line"), unique("q"));
    let include = unique("*.");
    let reply = SearchResult {
        matches: vec![SearchMatch {
            path: path.clone(),
            line: 7,
            text: text.clone(),
        }],
        truncated: true,
    };
    let (bridge, seen) = mock(move |_| HostReply::Matches(reply.clone()));
    let (outcome, _) = engine::run(
        workspace().wasm,
        &tool(
            "search_text",
            &[
                ("query", Value::Str(query.clone())),
                ("max_matches", Value::Int(9000)),
                ("regex", Value::Bool(true)),
                ("include", Value::Str(include.clone())),
                ("include_ignored", Value::Bool(true)),
            ],
        ),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.starts_with(&format!("{path}:7: {text}\n")));
    assert!(output.text.contains("limit"));
    assert_eq!(
        *seen.borrow(),
        vec![HostRequest::SearchPattern {
            path: ".".into(),
            pattern: query,
            regex: true,
            ignore_case: false,
            include: Some(include),
            max_matches: 500,
            include_ignored: true,
        }]
    );
}

#[test]
fn find_tool_lists_entries_and_truncation() {
    let (file, directory, link) = (unique("src/f"), unique("src/d"), unique("l"));
    let (glob, within) = (unique("*"), unique("src"));
    let reply = FindResult {
        entries: vec![
            FoundEntry {
                path: file.clone(),
                kind: EntryKind::File,
            },
            FoundEntry {
                path: directory.clone(),
                kind: EntryKind::Directory,
            },
            FoundEntry {
                path: link.clone(),
                kind: EntryKind::Symlink,
            },
        ],
        truncated: true,
    };
    let (bridge, seen) = mock(move |_| HostReply::Found(reply.clone()));
    let (outcome, _) = engine::run(
        workspace().wasm,
        &tool(
            "find_files",
            &[
                ("pattern", Value::Str(glob.clone())),
                ("path", Value::Str(within.clone())),
                ("max_results", Value::Int(0)),
            ],
        ),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(
        output
            .text
            .starts_with(&format!("{file}\n{directory}/\n{link} (link)\n")),
        "{}",
        output.text
    );
    assert!(output.text.contains("limit"));
    assert_eq!(
        *seen.borrow(),
        vec![HostRequest::Find {
            path: within,
            glob,
            max_results: 1,
            include_ignored: false,
        }]
    );
}

#[test]
fn git_tool_renders_status_from_host_calls() {
    let builtin = builtin("agent206.git").unwrap().unwrap();
    let (branch, path) = (unique("branch"), unique("file"));
    let status = GitStatus {
        branch: Some(branch.clone()),
        head: None,
        entries: vec![GitEntry {
            path: path.clone(),
            area: GitArea::Staged,
            change: GitChange::Added,
        }],
        truncated: false,
    };
    let (bridge, seen) = mock(move |_| HostReply::GitStatus(status.clone()));
    let (outcome, _) = engine::run(
        builtin.wasm,
        &tool("git_status", &[]),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert_eq!(
        output.text,
        format!("on {branch}, no commits yet\nstaged added {path}")
    );
    assert_eq!(*seen.borrow(), vec![HostRequest::GitStatus]);
}

/// A diff at the host's limit still fits the outcome limit once the guest
/// adds its headers, however long the path.
#[test]
fn long_diffs_fit_the_outcome_limit() {
    let builtin = builtin("agent206.git").unwrap().unwrap();
    let limits = Limits::default();
    let path = unique("p").repeat(limits.output_bytes / 16);
    let reply = GitDiff {
        text: "+x\n".repeat(limits.output_bytes / 4),
        binary: false,
        truncated: true,
    };
    let (bridge, _) = mock(move |_| HostReply::Diff(reply.clone()));
    let (outcome, _) = engine::run(
        builtin.wasm,
        &tool("git_diff", &[("path", Value::Str(path.clone()))]),
        limits,
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.starts_with(&format!("--- a/{path}\n")));
    assert!(output.text.ends_with(" bytes]"));
}

#[test]
fn web_tool_reports_status_type_and_text() {
    let builtin = builtin("agent206.web").unwrap().unwrap();
    let (page, url) = (
        unique("page"),
        format!("https://{}.example/a", unique("site")),
    );
    let body = page.clone().into_bytes();
    let (bridge, seen) = mock(move |_| {
        HostReply::Fetched(FetchResponse {
            status: 404,
            content_type: Some("text/plain".into()),
            body: body.clone().into(),
            truncated: true,
            redirected: false,
        })
    });
    let invocation = tool("fetch_url", &[("url", Value::Str(format!("{url}#part")))]);
    let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert_eq!(
        output.text,
        format!(
            "HTTP 404\nContent-Type: text/plain\n\n{page}\n[the response continues; it was cut at a limit]"
        )
    );
    // The fragment never reaches the host call.
    assert_eq!(*seen.borrow(), vec![HostRequest::WebFetch { url }]);
}

#[test]
fn web_search_tool_asks_the_host_and_lists_what_it_found() {
    let builtin = builtin("agent206.web").unwrap().unwrap();
    let (query, title, snippet) = (unique("query"), unique("title"), unique("snippet"));
    let results = abi::WebResults {
        service: "brave".into(),
        results: vec![
            abi::WebResult {
                title: Some(title.clone()),
                url: "https://a.example/".into(),
                snippet: Some(snippet.clone()),
                published: Some("2026-12-01".into()),
                ..Default::default()
            },
            abi::WebResult {
                url: "https://b.example/".into(),
                ..Default::default()
            },
        ],
    };
    let (bridge, seen) = mock(move |_| HostReply::WebResults(results.clone()));
    let invocation = tool(
        "web_search",
        &[
            ("query", Value::Str(query.clone())),
            ("count", Value::Int(2)),
            ("type", Value::Str("neural".into())),
        ],
    );
    let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    let shown: serde_json::Value = serde_json::from_str(&output.text).unwrap();
    // Only what the service returned, in its order.
    assert_eq!(
        shown,
        serde_json::json!({
            "service": "brave",
            "query": query,
            "results": [
                {"title": title, "url": "https://a.example/", "snippet": snippet, "published": "2026-12-01"},
                {"url": "https://b.example/"},
            ],
        })
    );
    // `type` reaches the host as the search mode; nothing else is guessed.
    assert_eq!(
        *seen.borrow(),
        vec![HostRequest::WebSearch(abi::WebSearchRequest {
            query,
            count: Some(2),
            mode: Some("neural".into()),
            ..Default::default()
        })]
    );
}

/// A body the host cut inside a multibyte character is still shown as text.
#[test]
fn web_tool_keeps_text_cut_mid_character() {
    let builtin = builtin("agent206.web").unwrap().unwrap();
    let page = unique("page");
    let mut body = format!("{page}€").into_bytes();
    body.pop();
    let (bridge, _) = mock(move |_| {
        HostReply::Fetched(FetchResponse {
            status: 200,
            content_type: None,
            body: body.clone().into(),
            truncated: true,
            redirected: false,
        })
    });
    let invocation = tool(
        "fetch_url",
        &[("url", Value::Str("https://a.example/".into()))],
    );
    let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert_eq!(
        output.text,
        format!("HTTP 200\n\n{page}\n[the response continues; it was cut at a limit]")
    );
}

#[test]
fn budgets_stop_the_guest() {
    let reply = |_: &HostRequest| HostReply::Directory(vec![]);
    let (fuel, _) = engine::run(
        workspace().wasm,
        &tool("list_directory", &[]),
        Limits {
            fuel: 1_000,
            ..Limits::default()
        },
        mock(reply).0,
    );
    assert!(matches!(fuel, Err(EngineError::OutOfFuel(_))), "{fuel:?}");
    let (calls, _) = engine::run(
        workspace().wasm,
        &panel(None),
        Limits {
            host_calls: 0,
            ..Limits::default()
        },
        mock(reply).0,
    );
    assert!(
        matches!(
            calls,
            Err(EngineError::Abi(AbiViolation::HostCalls { limit: 0 }))
        ),
        "{calls:?}"
    );
}

/// A module whose invoke returns `output` verbatim, plus `body` as extra code.
fn module(output: &[u8], body: &str) -> String {
    let escaped: String = output.iter().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
            (import "a206" "host_call" (func $call (param i32 i32) (result i32)))
            (import "a206" "host_take" (func $take (param i32 i32) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "{escaped}")
            (func (export "a206_buffer") (param i32) (result i32) i32.const 4096)
            (func (export "a206_invoke") (param i32) (result i64) {body} i64.const {}))"#,
        output.len()
    )
}
fn run_module(wat: &str, invocation: &Invocation) -> Result<Outcome, EngineError> {
    let (bridge, _) = mock(move |_| HostReply::Done);
    engine::run(wat.as_bytes(), invocation, Limits::default(), bridge).0
}

#[test]
fn a_trigger_check_returns_a_bounded_cursor() {
    let check = Invocation {
        abi: ABI,
        call: Call::Trigger {
            name: "changed".into(),
            job: "job".into(),
            args: Args::new(),
            cursor: None,
        },
    };
    let answer = |cursor: usize| {
        rmp_serde::to_vec_named(&Outcome::Trigger(TriggerOutput {
            fired: Some("changed".into()),
            cursor: Some(serde_bytes::ByteBuf::from(vec![7; cursor])),
        }))
        .unwrap()
    };
    let fits = run_module(&module(&answer(MAX_TRIGGER_CURSOR), ""), &check);
    assert!(matches!(fits, Ok(Outcome::Trigger(_))), "{fits:?}");
    let over = run_module(&module(&answer(MAX_TRIGGER_CURSOR + 1), ""), &check);
    assert!(matches!(over, Err(EngineError::Cursor)), "{over:?}");
    let tool_answer = rmp_serde::to_vec_named(&Outcome::Tool(ToolOutput {
        text: String::new(),
    }))
    .unwrap();
    let wrong = run_module(&module(&tool_answer, ""), &check);
    assert!(
        matches!(
            wrong,
            Err(EngineError::WrongOutcome {
                expected: "trigger"
            })
        ),
        "{wrong:?}"
    );
}

/// INT-027 / AUTH-042: hook calls accept only valid attenuating HookVerdict
/// outcomes, reject invalid/oversized verdict text, reject wrong outcome kinds,
/// and keep existing bundled extensions working via the SDK default.
#[test]
fn hook_invocations_enforce_outcome_kind_and_verdict_bounds() {
    let call = Invocation {
        abi: ABI,
        call: Call::Hook {
            name: "guard".into(),
            event: HookEvent::PreToolUse,
            payload: HookPayload {
                thread: unique("thread"),
                tool: Some("read_text_file".into()),
                arguments_summary: Some("{\"path\":\"a.rs\"}".into()),
                ..Default::default()
            },
        },
    };
    // Existing bundled extensions compile with the SDK default and return Continue.
    let (default_outcome, _) = engine::run(
        workspace().wasm,
        &call,
        Limits::default(),
        mock(|_| HostReply::Done).0,
    );
    assert_eq!(
        default_outcome.unwrap(),
        Outcome::Hook(HookVerdict::Continue)
    );

    for verdict in [
        HookVerdict::Continue,
        HookVerdict::Annotate {
            message: "note".into(),
        },
        HookVerdict::Ask {
            reason: "needs review".into(),
        },
        HookVerdict::Deny {
            reason: "disallowed".into(),
        },
    ] {
        let encoded = rmp_serde::to_vec_named(&Outcome::Hook(verdict.clone())).unwrap();
        let got = run_module(&module(&encoded, ""), &call).unwrap();
        assert_eq!(got, Outcome::Hook(verdict));
    }

    // Empty or oversized verdict text is rejected as a protocol error.
    let empty = rmp_serde::to_vec_named(&Outcome::Hook(HookVerdict::Deny {
        reason: "   ".into(),
    }))
    .unwrap();
    assert!(matches!(
        run_module(&module(&empty, ""), &call),
        Err(EngineError::HookVerdict(HookVerdictError::Empty))
    ));
    let oversized = rmp_serde::to_vec_named(&Outcome::Hook(HookVerdict::Annotate {
        message: "x".repeat(MAX_HOOK_TEXT + 1),
    }))
    .unwrap();
    let err = run_module(&module(&oversized, ""), &call).unwrap_err();
    assert!(matches!(
        err,
        EngineError::HookVerdict(HookVerdictError::TooLong)
    ));
    assert_eq!(classify(&err), Some(ErrorKind::Protocol));

    // Answering a Hook call with a Tool outcome is rejected.
    let tool_answer = rmp_serde::to_vec_named(&Outcome::Tool(ToolOutput {
        text: String::new(),
    }))
    .unwrap();
    let wrong = run_module(&module(&tool_answer, ""), &call);
    assert!(
        matches!(wrong, Err(EngineError::WrongOutcome { expected: "hook" })),
        "{wrong:?}"
    );
}

#[test]
fn malformed_guest_output_is_rejected() {
    let garbage = run_module(&module(b"\xc1", ""), &panel(None));
    assert!(
        matches!(garbage, Err(EngineError::Output(_))),
        "{garbage:?}"
    );
    let tool_answer = rmp_serde::to_vec_named(&Outcome::Tool(ToolOutput {
        text: String::new(),
    }))
    .unwrap();
    let wrong = run_module(&module(&tool_answer, ""), &panel(None));
    assert!(
        matches!(wrong, Err(EngineError::WrongOutcome { expected: "panel" })),
        "{wrong:?}"
    );
    let button = Node::Button {
        id: "same".into(),
        label: String::new(),
    };
    let duplicate = rmp_serde::to_vec_named(&Outcome::Panel(View {
        nodes: vec![button.clone(), button],
    }))
    .unwrap();
    let invalid = run_module(&module(&duplicate, ""), &panel(None));
    assert!(matches!(invalid, Err(EngineError::View(_))), "{invalid:?}");
    let oversized = format!(
        r#"(module (memory (export "memory") 1)
            (func (export "a206_buffer") (param i32) (result i32) i32.const 0)
            (func (export "a206_invoke") (param i32) (result i64) i64.const {}))"#,
        Limits::default().output_bytes + 1
    );
    assert!(matches!(
        run_module(&oversized, &panel(None)),
        Err(EngineError::OutputTooLarge { .. })
    ));
}

#[test]
fn abi_misuse_traps() {
    let take = module(b"", "(drop (call $take (i32.const 0) (i32.const 1)))");
    assert!(matches!(
        run_module(&take, &panel(None)),
        Err(EngineError::Abi(AbiViolation::NoPendingReply))
    ));
    let out_of_bounds = module(b"", "(drop (call $call (i32.const 65535) (i32.const 64)))");
    assert!(matches!(
        run_module(&out_of_bounds, &panel(None)),
        Err(EngineError::Abi(AbiViolation::RequestBounds))
    ));
    let undecodable = module(b"\xc1", "(drop (call $call (i32.const 0) (i32.const 1)))");
    assert!(matches!(
        run_module(&undecodable, &panel(None)),
        Err(EngineError::Abi(AbiViolation::RequestDecode(_)))
    ));
}

#[test]
fn ambient_imports_are_denied() {
    let wasi = r#"(module (import "wasi_snapshot_preview1" "fd_write" (func)) (memory (export "memory") 1))"#;
    assert!(matches!(
        run_module(wasi, &panel(None)),
        Err(EngineError::Instantiate(_))
    ));
}

#[test]
fn worker_relays_host_calls_over_frames() {
    let name = unique("entry");
    let start = worker::Start {
        extension: "agent206.workspace".into(),
        module: None,
        invocation: tool("list_directory", &[]),
        limits: Limits::default(),
    };
    let mut input = a206_protocol::encode(&start).unwrap();
    input.extend(
        a206_protocol::encode(&HostReply::Directory(vec![entry(
            &name,
            EntryKind::Directory,
        )]))
        .unwrap(),
    );
    let output = worker::serve(std::io::Cursor::new(input), Vec::new()).unwrap();
    let frames: Vec<worker::Frame> = a206_protocol::Decoder::default().feed(&output).unwrap();
    assert_eq!(
        frames,
        vec![
            worker::Frame::Host(HostRequest::ListDirectory { path: ".".into() }),
            worker::Frame::Done(Ok(Outcome::Tool(ToolOutput {
                text: format!("{name}/")
            }))),
        ]
    );
}

#[test]
fn worker_runs_a_supplied_module_for_an_unbundled_id() {
    let workspace = crate::builtin("agent206.workspace").unwrap().unwrap();
    let name = unique("entry");
    let start = worker::Start {
        extension: unique("installed."),
        module: Some(serde_bytes::ByteBuf::from(workspace.wasm.to_vec())),
        invocation: tool("list_directory", &[]),
        limits: Limits::default(),
    };
    let mut input = a206_protocol::encode(&start).unwrap();
    input.extend(
        a206_protocol::encode(&HostReply::Directory(vec![entry(
            &name,
            EntryKind::Directory,
        )]))
        .unwrap(),
    );
    let output = worker::serve(std::io::Cursor::new(input), Vec::new()).unwrap();
    let frames: Vec<worker::Frame> = a206_protocol::Decoder::default().feed(&output).unwrap();
    assert_eq!(
        frames.last(),
        Some(&worker::Frame::Done(Ok(Outcome::Tool(ToolOutput {
            text: format!("{name}/")
        }))))
    );
    // Bytes that are not a module fail as the extension's invalid request.
    let start = worker::Start {
        module: Some(serde_bytes::ByteBuf::from(unique("not wasm").into_bytes())),
        ..start
    };
    let output = worker::serve(
        std::io::Cursor::new(a206_protocol::encode(&start).unwrap()),
        Vec::new(),
    )
    .unwrap();
    let frames: Vec<worker::Frame> = a206_protocol::Decoder::default().feed(&output).unwrap();
    let [worker::Frame::Done(Err(report))] = frames.as_slice() else {
        panic!("expected one failed result, got {frames:?}");
    };
    assert_eq!(report.kind, ErrorKind::InvalidRequest);
}

#[test]
fn worker_reports_failures_as_structured_values() {
    let start = worker::Start {
        extension: unique("missing."),
        module: None,
        invocation: panel(None),
        limits: Limits::default(),
    };
    let output = worker::serve(
        std::io::Cursor::new(a206_protocol::encode(&start).unwrap()),
        Vec::new(),
    )
    .unwrap();
    let frames: Vec<worker::Frame> = a206_protocol::Decoder::default().feed(&output).unwrap();
    let [worker::Frame::Done(Err(report))] = frames.as_slice() else {
        panic!("expected one failed result, got {frames:?}");
    };
    assert_eq!(report.kind, ErrorKind::NotFound);
    // A channel that closes mid-invocation is a worker error, not a result.
    let truncated = worker::Start {
        extension: "agent206.workspace".into(),
        module: None,
        invocation: tool("list_directory", &[]),
        limits: Limits::default(),
    };
    let output = worker::serve(
        std::io::Cursor::new(a206_protocol::encode(&truncated).unwrap()),
        Vec::new(),
    )
    .unwrap();
    let frames: Vec<worker::Frame> = a206_protocol::Decoder::default().feed(&output).unwrap();
    let Some(worker::Frame::Done(Err(report))) = frames.last() else {
        panic!("expected a failed result, got {frames:?}");
    };
    assert_eq!(report.kind, ErrorKind::Unavailable);
}

#[test]
fn bundled_skill_guest_only_uses_the_scoped_skill_imports() {
    let builtin = builtin("agent206.skills").unwrap().unwrap();
    let (bridge, seen) =
        mock(|_: &HostRequest| HostReply::File(b"complete approved instructions".to_vec().into()));
    let (result, _) = engine::run(
        builtin.wasm,
        &Invocation {
            abi: ABI,
            call: Call::Tool {
                name: "skill_info".into(),
                args: [("name".into(), Value::Str("notes".into()))].into(),
            },
        },
        Limits::default(),
        bridge,
    );
    assert!(
        matches!(result.unwrap(), Outcome::Tool(output) if output.text == "complete approved instructions")
    );
    assert_eq!(
        *seen.borrow(),
        vec![HostRequest::SkillRead {
            name: "notes".into(),
            path: None
        }]
    );
}

fn memory() -> Builtin {
    builtin("agent206.memory").unwrap().unwrap()
}
/// A workspace of far more memory notes than one search may read, so the
/// guest's own bounds stop it; each `ReadFile` returns `text(index)`.
fn memory_corpus(
    text: impl Fn(usize) -> String + 'static,
) -> impl FnMut(&HostRequest) -> HostReply + 'static {
    const NOTES: usize = 400;
    move |request| match request {
        HostRequest::ListDirectory { path } if path == "." => HostReply::Directory(vec![
            entry("MEMORY.md", EntryKind::File),
            entry("memory", EntryKind::Directory),
        ]),
        HostRequest::ListDirectory { .. } => HostReply::Directory(
            (0..NOTES)
                .map(|index| DirEntry {
                    name: format!("{index:04}.md"),
                    kind: EntryKind::File,
                    // Unknown sizes: the guest must bound what it reads itself.
                    size: None,
                })
                .collect(),
        ),
        HostRequest::ReadFile { path } => {
            let index = path
                .trim_start_matches("memory/")
                .trim_end_matches(".md")
                .parse()
                .unwrap_or(NOTES);
            HostReply::File(text(index).into_bytes().into())
        }
        other => panic!("memory_search sent {other:?}"),
    }
}

/// The costliest inputs for the guest's loading and ranking still finish
/// inside the default fuel, host-call and output limits: the guest's own
/// work meter stops it first and says how much it searched.
#[test]
fn memory_search_at_its_bounds_fits_the_invocation_limits() {
    // Non-ASCII terms of every length from 1 to 24 characters, so no word
    // is ruled out by its length and odd-length ASCII words are compared.
    let query = (1..=24)
        .map(|n| format!("{}q", "ж".repeat(n - 1)))
        .collect::<Vec<_>>()
        .join(" ");
    let note = |unit: &str, index: usize| unit.repeat(8 * 1024 / unit.len() + index % 3);
    // Each note about 8 KiB.
    type Generate = Box<dyn Fn(usize) -> String>;
    let corpora: Vec<(&str, Generate)> = vec![
        // The most words per byte.
        (
            "short words",
            Box::new(move |i| note("ab Cd e ij kl mn op q\n", i)),
        ),
        // The most lines per byte.
        ("blank lines", Box::new(move |i| note("\n", i))),
        // A separator character that is not ASCII between every letter.
        ("wide separators", Box::new(move |i| note("a—", i))),
        // Single non-ASCII characters, each its own word.
        (
            "distinct characters",
            Box::new(|i| {
                (0..2700)
                    .filter_map(|k| char::from_u32(0xc0 + ((i * 2700 + k) % 0x1f00) as u32))
                    .flat_map(|c| [c, ' '])
                    .collect()
            }),
        ),
        // Cyrillic words of the query's lengths, lowercased to compare.
        (
            "cased words",
            Box::new(|i| {
                (0..900)
                    .map(|k| "Жжэ".chars().cycle().skip(i + k).take(1 + (i * 7 + k) % 24))
                    .map(String::from_iter)
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
        ),
        (
            "mixed scripts",
            Box::new(move |i| note("ÄÖÜ ÆØÅ Ωμέγα Жук 日本 語 ", i)),
        ),
    ];
    for (label, text) in corpora {
        let (bridge, seen) = mock(memory_corpus(text));
        let (outcome, _) = engine::run(
            memory().wasm,
            &tool(
                "memory_search",
                &[
                    ("query", Value::Str(query.clone())),
                    ("max_results", Value::Int(20)),
                ],
            ),
            Limits::default(),
            bridge,
        );
        let Ok(Outcome::Tool(output)) = outcome else {
            panic!("{label}: expected tool output, got {outcome:?}");
        };
        assert!(
            output.text.contains("[stopped at a bound after "),
            "{label}: {}",
            output.text
        );
        assert!(
            seen.borrow().iter().all(|r| matches!(
                r,
                HostRequest::ListDirectory { .. } | HostRequest::ReadFile { .. }
            )),
            "{label}: searching only lists and reads"
        );
    }
}

#[test]
fn memory_tools_refuse_paths_before_any_host_call() {
    let note = || ("text", Value::Str(unique("note")));
    for (name, args) in [
        (
            "memory_get",
            vec![("path", Value::Str(format!("src/{}.md", unique("s"))))],
        ),
        (
            "memory_save",
            vec![("path", Value::Str("MEMORY.md".into())), note()],
        ),
        (
            "memory_save",
            vec![
                ("path", Value::Str(format!("memory/../{}.md", unique("s")))),
                note(),
            ],
        ),
    ] {
        let (bridge, seen) = mock(|request| panic!("host call {request:?}"));
        let (outcome, _) =
            engine::run(memory().wasm, &tool(name, &args), Limits::default(), bridge);
        let Ok(Outcome::Failed(error)) = outcome else {
            panic!("expected a refusal, got {outcome:?}");
        };
        assert_eq!(error.code, "not_memory_path");
        assert!(seen.borrow().is_empty());
    }
}

#[test]
fn memory_save_creates_a_note_through_write_calls() {
    let path = format!("memory/{}/{}.md", unique("d"), unique("n"));
    let text = unique("note ");
    let (bridge, seen) = mock(|request| match request {
        HostRequest::ReadFile { .. } => HostReply::Failed(HostFailure {
            code: HostErrorCode::NotFound,
            message: "no such file or directory".into(),
        }),
        _ => HostReply::Done,
    });
    let (outcome, _) = engine::run(
        memory().wasm,
        &tool(
            "memory_save",
            &[
                ("path", Value::Str(path.clone())),
                ("text", Value::Str(text.clone())),
            ],
        ),
        Limits::default(),
        bridge,
    );
    assert_eq!(
        outcome.unwrap(),
        Outcome::Tool(ToolOutput {
            text: format!("created {path}, lines 1-1")
        })
    );
    let parent = path.rsplit_once('/').unwrap().0.to_string();
    assert_eq!(
        *seen.borrow(),
        vec![
            HostRequest::ReadFile { path: path.clone() },
            HostRequest::CreateDirectory { path: parent },
            HostRequest::WriteFile {
                path,
                contents: format!("{text}\n").into_bytes().into(),
                overwrite: false,
            },
        ]
    );
}

#[test]
fn patch_tool_sends_parsed_files_and_reports_what_was_written() {
    let (path, old, new) = (unique("src/f"), unique("old"), unique("new"));
    let diff = format!("--- a/{path}\n+++ b/{path}\n@@ -2 +2 @@\n-{old}\n+{new}\n");
    let run = |reply: HostReply, check_only: bool| {
        let (bridge, seen) = mock(move |_| reply.clone());
        let (outcome, _) = engine::run(
            workspace().wasm,
            &tool(
                "apply_patch",
                &[
                    ("patch", Value::Str(diff.clone())),
                    ("check_only", Value::Bool(check_only)),
                ],
            ),
            Limits::default(),
            bridge,
        );
        (outcome, seen.take())
    };
    let expected = |check_only| {
        vec![HostRequest::PatchFiles {
            files: vec![FilePatch {
                path: path.clone(),
                change: FileChange::Modify,
                hunks: vec![Hunk {
                    old_start: 2,
                    lines: vec![
                        PatchLine::Remove(format!("{old}\n")),
                        PatchLine::Add(format!("{new}\n")),
                    ],
                }],
            }],
            check_only,
        }]
    };

    let written = PatchResult {
        changed: vec![path.clone()],
        failed: None,
    };
    let (outcome, seen) = run(HostReply::Patched(written), false);
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert_eq!(output.text, format!("changed {path} (1 hunk)"));
    assert_eq!(seen, expected(false));

    let (outcome, seen) = run(HostReply::Patched(PatchResult::default()), true);
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.contains("would") && output.text.contains(&path));
    assert_eq!(seen, expected(true));

    // A write that fails after another succeeded names both, so a partial
    // patch is never reported as none or as all.
    let (earlier, message) = (unique("earlier"), unique("message"));
    let partial = PatchResult {
        changed: vec![earlier.clone()],
        failed: Some(PatchFailure {
            path: path.clone(),
            failure: HostFailure {
                code: HostErrorCode::Io,
                message: message.clone(),
            },
        }),
    };
    let (outcome, _) = run(HostReply::Patched(partial), false);
    let Ok(Outcome::Failed(error)) = outcome else {
        panic!("expected a failure, got {outcome:?}");
    };
    assert_eq!(error.code, HostErrorCode::Io.as_str());
    for part in [&path, &earlier, &message] {
        assert!(error.message.contains(part.as_str()), "{}", error.message);
    }
}

#[test]
fn patch_tool_refuses_a_malformed_diff_without_a_host_call() {
    let (bridge, seen) = mock(|_| HostReply::Done);
    let (outcome, _) = engine::run(
        workspace().wasm,
        &tool(
            "apply_patch",
            &[("patch", Value::Str(unique("not a diff")))],
        ),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Failed(error)) = outcome else {
        panic!("expected a failure, got {outcome:?}");
    };
    assert_eq!(error.code, "invalid_patch");
    assert!(seen.borrow().is_empty());
}

fn web_page(body: Vec<u8>, content_type: &str) -> impl FnMut(&HostRequest) -> HostReply + 'static {
    redirected_page(body, content_type, false)
}
fn redirected_page(
    body: Vec<u8>,
    content_type: &str,
    redirected: bool,
) -> impl FnMut(&HostRequest) -> HostReply + 'static {
    let content_type = content_type.to_string();
    move |_| {
        HostReply::Fetched(FetchResponse {
            status: 200,
            content_type: Some(content_type.clone()),
            body: body.clone().into(),
            truncated: false,
            redirected,
        })
    }
}

#[test]
fn page_reader_returns_readable_markdown_and_metadata() {
    let builtin = builtin("agent206.web").unwrap().unwrap();
    let (title, words, script) = (unique("title"), unique("words"), unique("script"));
    let html = format!(
        "<html><head><title>{title}</title><meta name=description content=\"{words}\"></head>\
<body><nav>{script}</nav><main><h1>{title}</h1><p>{words}</p></main><script>{script}</script></body></html>"
    );
    let url = format!("https://{}.example/p", unique("h"));
    let (bridge, seen) = mock(web_page(html.into_bytes(), "text/html; charset=utf-8"));
    let invocation = tool(
        "read_web_page",
        &[
            ("url", Value::Str(format!("{url}#frag"))),
            ("include_metadata", Value::Bool(true)),
        ],
    );
    let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert_eq!(
        output.text,
        format!(
            "HTTP 200\nContent-Type: text/html; charset=utf-8\nTitle: {title}\nDescription: {words}\n\n# {title}\n\n{words}"
        )
    );
    assert!(!output.text.contains(&script));
    assert_eq!(*seen.borrow(), vec![HostRequest::WebFetch { url }]);

    // Plain text is returned as it is, and `max_bytes` cuts it.
    let (bridge, _) = mock(web_page(
        format!("{words}{words}").into_bytes(),
        "text/plain",
    ));
    let invocation = tool(
        "read_web_page",
        &[
            ("url", Value::Str("https://a.example/".into())),
            ("max_bytes", Value::Int(words.len() as i64)),
        ],
    );
    let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.ends_with(&format!(
        "\n\n{words}\n[the response continues; it was cut at a limit]"
    )));

    // A limit that falls inside the first character shows no text, but the
    // page is not called unreadable.
    let (bridge, _) = mock(web_page("é".repeat(4).into_bytes(), "text/plain"));
    let invocation = tool(
        "read_web_page",
        &[
            ("url", Value::Str("https://a.example/".into())),
            ("max_bytes", Value::Int(1)),
        ],
    );
    let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(
        output
            .text
            .ends_with("\n\n\n[the response continues; it was cut at a limit]"),
        "{}",
        output.text
    );

    // After a redirect the page's own address is unknown, so relative links
    // keep only their text; absolute ones are still links.
    let (path, other) = (unique("path"), format!("https://{}.example/", unique("o")));
    let html = format!("<p><a href=\"/{path}\">rel</a> <a href=\"{other}\">abs</a></p>");
    for (redirected, expected) in [
        (
            false,
            format!("[rel](https://a.example/{path}) [abs]({other})"),
        ),
        (true, format!("rel [abs]({other})")),
    ] {
        let (bridge, _) = mock(redirected_page(
            html.clone().into_bytes(),
            "text/html",
            redirected,
        ));
        let invocation = tool(
            "read_web_page",
            &[("url", Value::Str("https://a.example/".into()))],
        );
        let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
        let Ok(Outcome::Tool(output)) = outcome else {
            panic!("expected tool output, got {outcome:?}");
        };
        assert!(output.text.ends_with(&expected), "{}", output.text);
    }

    let (bridge, seen) = mock(web_page(Vec::new(), "text/html"));
    let invocation = tool(
        "read_web_page",
        &[
            ("url", Value::Str("https://a.example/".into())),
            ("format", Value::Str(unique("pdf"))),
        ],
    );
    let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
    assert!(
        matches!(&outcome, Ok(Outcome::Failed(error)) if error.code == "invalid_argument"),
        "{outcome:?}"
    );
    assert!(
        seen.borrow().is_empty(),
        "nothing is fetched for a bad argument"
    );
}

/// The largest page the host returns is read within the invocation's
/// default fuel whatever it is made of: extraction meters its own work and
/// stops with a notice. Each shape stresses a different part of it.
#[test]
fn page_reader_reads_the_largest_page_within_its_fuel() {
    let builtin = builtin("agent206.web").unwrap().unwrap();
    let repeat = |piece: &str| {
        let mut html = String::new();
        while html.len() < 512 * 1024 {
            html.push_str(piece);
        }
        html
    };
    let shapes = [
        repeat(
            "<li><a href=\"/p?q=1&amp;r=2\" class=\"x y\">a&amp;b &#x263A;</a> <code>c</code></li>\n",
        ),
        repeat("<span>x</span>"),
        repeat("<a href=\"/x\">y</a>"),
        repeat("<a href=\"../a/./b/../c?d\">y</a>"),
        repeat("<nav><a href=\"/x\"><ul><li>y</li></ul></a></nav>"),
        format!(
            "<a href=\"https://a.example/{}\">t</a> {}",
            "x".repeat(150_000),
            repeat("word ")
        ),
        format!(
            "<a href=\"https://a.example/{}\">t</a> {}",
            "x".repeat(40_000),
            repeat("word ")
        ),
        repeat(&format!("<a href=\"/{}\">t</a>", "x".repeat(2_000))),
        repeat("plain words of text here and there "),
        repeat("a&amp;b &lt; "),
        repeat("<p></p>"),
        format!("<script>{}", repeat("var x = 1; ")),
        format!("<!--{}", repeat("a comment ")),
        format!("<a href=\"{}", repeat("x")),
        repeat("x"),
        repeat("& "),
        repeat("1 < 2 "),
        repeat("&#x263A;"),
    ];
    for (index, html) in shapes.into_iter().enumerate() {
        for format in ["markdown", "text"] {
            let (bridge, _) = mock(web_page(html.clone().into_bytes(), "text/html"));
            let invocation = tool(
                "read_web_page",
                &[
                    ("url", Value::Str("https://a.example/".into())),
                    ("format", Value::Str(format.into())),
                ],
            );
            let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
            let Ok(Outcome::Tool(output)) = outcome else {
                panic!("shape {index}, {format}: expected tool output, got {outcome:?}");
            };
            assert!(
                output.text.ends_with("cut at a limit]"),
                "shape {index}, {format}: {}",
                &output.text[output.text.len().saturating_sub(200)..]
            );
        }
    }
}

#[test]
fn page_trigger_fires_only_when_the_readable_text_changes() {
    let builtin = builtin("agent206.web").unwrap().unwrap();
    let url = format!("https://{}.example/p", unique("h"));
    let check = |html: &str, cursor: Option<serde_bytes::ByteBuf>| {
        let invocation = Invocation {
            abi: ABI,
            call: Call::Trigger {
                name: "page_changed".into(),
                job: unique("job"),
                args: [("url".to_owned(), Value::Str(format!("{url}#frag")))].into(),
                cursor,
            },
        };
        let (bridge, seen) = mock(web_page(html.as_bytes().to_vec(), "text/html"));
        let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
        assert_eq!(
            *seen.borrow(),
            vec![HostRequest::WebFetch { url: url.clone() }]
        );
        match outcome {
            Ok(Outcome::Trigger(output)) => output,
            other => panic!("expected a trigger check, got {other:?}"),
        }
    };
    let (before, after, script) = (unique("before"), unique("after"), unique("script"));
    let page = |words: &str, script: &str| {
        format!("<html><body><p>{words}</p><script>{script}</script></body></html>")
    };
    // The first check records the page without firing.
    let first = check(&page(&before, &script), None);
    assert_eq!(first.fired, None);
    let kept = first.cursor.clone();
    assert!(kept.is_some());
    // Markup the reader drops is no change.
    let same = check(&page(&before, &unique("other")), kept.clone());
    assert_eq!((same.fired, &same.cursor), (None, &kept));
    let changed = check(&page(&after, &script), kept.clone());
    let report = changed.fired.expect("a changed page fires");
    assert!(report.contains(&url) && report.contains(&after), "{report}");
    assert!(!report.contains(&script), "{report}");
    assert_ne!(changed.cursor, kept);
    // The next check compares with the changed page.
    let settled = check(&page(&after, &script), changed.cursor.clone());
    assert_eq!(settled.fired, None);
}

#[test]
fn page_trigger_fails_rather_than_fires_on_an_error_status() {
    let builtin = builtin("agent206.web").unwrap().unwrap();
    let invocation = Invocation {
        abi: ABI,
        call: Call::Trigger {
            name: "page_changed".into(),
            job: unique("job"),
            args: [(
                "url".to_owned(),
                Value::Str(format!("https://{}.example/", unique("h"))),
            )]
            .into(),
            cursor: Some(vec![1; 8].into()),
        },
    };
    let (bridge, _) = mock(|_| {
        HostReply::Fetched(FetchResponse {
            status: 503,
            content_type: Some("text/html".into()),
            body: b"<p>down</p>".to_vec().into(),
            truncated: false,
            redirected: false,
        })
    });
    let (outcome, _) = engine::run(builtin.wasm, &invocation, Limits::default(), bridge);
    let Ok(Outcome::Failed(error)) = outcome else {
        panic!("expected a failure, got {outcome:?}");
    };
    assert_eq!(error.code, "http_status");
}

fn viewers() -> Builtin {
    builtin("agent206.viewers").unwrap().unwrap()
}

#[test]
fn viewers_wasm_module_stays_compact_and_read_only() {
    let builtin = viewers();
    assert!(
        builtin.wasm.len() < 3 * 1024 * 1024,
        "viewers wasm module is {} bytes; must stay under 3 MiB",
        builtin.wasm.len()
    );
    assert_eq!(
        builtin.manifest.capabilities,
        [a206_core::Capability::ReadWorkspace].into_iter().collect()
    );
}

#[test]
fn viewers_notebook_tools_execute_in_wasm() {
    let path = format!("{}.ipynb", unique("nb"));
    let heading = unique("Heading");
    let notebook = serde_json::json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {
            "kernelspec": { "display_name": "Python 3", "name": "python3", "language": "python" }
        },
        "cells": [
            { "cell_type": "markdown", "source": [format!("# {heading}\n")] },
            {
                "cell_type": "code",
                "execution_count": 3,
                "source": ["x = 42\n", "print(x)\n"],
                "outputs": [
                    { "output_type": "stream", "name": "stdout", "text": "42\n" },
                    { "output_type": "display_data", "data": { "image/png": "MTIzNDU2Nzg=" } }
                ]
            }
        ]
    });
    let payload = serde_json::to_vec(&notebook).unwrap();

    let (bridge, seen) = mock({
        let payload = payload.clone();
        move |_| HostReply::File(payload.clone().into())
    });
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool("notebook_read", &[("path", Value::Str(path.clone()))]),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.contains(&heading), "{}", output.text);
    assert!(
        output.text.contains("[image/png: 8 bytes omitted]"),
        "{}",
        output.text
    );
    assert!(!output.text.contains("MTIzNDU2Nzg="));
    assert_eq!(
        *seen.borrow(),
        vec![HostRequest::ReadFile { path: path.clone() }]
    );

    let (bridge, _) = mock(move |_| HostReply::File(payload.clone().into()));
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool("notebook_outline", &[("path", Value::Str(path))]),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.contains(&format!("[0] markdown: # {heading}")));
    assert!(output.text.contains("[1] code [in 3] (2 lines): x = 42"));
}

#[test]
fn viewers_table_and_pdf_tools_execute_in_wasm() {
    let csv_path = format!("{}.csv", unique("tbl"));
    let val = unique("val");
    let csv = format!("key,note\r\n1,\"{val}, \"\"quoted\"\"\"\r\n2,second\r\n");
    let (bridge, _) = mock(move |_| HostReply::File(csv.as_bytes().to_vec().into()));
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool(
            "table_read",
            &[
                ("path", Value::Str(csv_path)),
                ("start_row", Value::Int(0)),
                ("max_rows", Value::Int(1)),
            ],
        ),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.contains("Rows: 2 total (showing 0..1)"));
    assert!(output.text.contains(&format!("{val}, \"quoted\"")));

    let pdf_path = format!("{}.pdf", unique("doc"));
    let title = unique("DocTitle");
    let body_text = unique("HelloWasmPdf");
    let stream = format!("BT /F1 12 Tf ({body_text}) Tj ET");
    let pdf_bytes = format!(
        "%PDF-1.4\n\
         1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
         2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
         3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>\nendobj\n\
         4 0 obj\n<< /Length {} >>\nstream\n{stream}\nendstream\nendobj\n\
         5 0 obj\n<< /Title ({title}) >>\nendobj\n\
         trailer\n<< /Size 6 /Root 1 0 R /Info 5 0 R >>\n%%EOF\n",
        stream.len()
    );
    let (bridge, _) = mock(move |_| HostReply::File(pdf_bytes.as_bytes().to_vec().into()));
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool("pdf_read", &[("path", Value::Str(pdf_path))]),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.contains("pdf_version: 1.4"), "{}", output.text);
    assert!(output.text.contains("encrypted: false"), "{}", output.text);
    assert!(
        output.text.contains("extractable_text_pages: 1"),
        "{}",
        output.text
    );
    assert!(
        output.text.contains(&format!("title: {title}")),
        "{}",
        output.text
    );
    assert!(output.text.contains(&body_text), "{}", output.text);
}

#[test]
fn viewers_overview_panel_executes_in_wasm() {
    let nb = format!("nb/{}.IPYNB", unique("f"));
    let pdf = format!("docs/{}.PDF", unique("d"));
    let (nb_ret, pdf_ret) = (nb.clone(), pdf.clone());
    let (bridge, seen) = mock(move |request| match request {
        HostRequest::Find { glob, .. } if glob == "*.[iI][pP][yY][nN][bB]" => {
            HostReply::Found(FindResult {
                entries: vec![FoundEntry {
                    path: nb_ret.clone(),
                    kind: EntryKind::File,
                }],
                truncated: false,
            })
        }
        HostRequest::Find { glob, .. } if glob == "*.[pP][dD][fF]" => {
            HostReply::Found(FindResult {
                entries: vec![FoundEntry {
                    path: pdf_ret.clone(),
                    kind: EntryKind::File,
                }],
                truncated: false,
            })
        }
        HostRequest::Find { .. } => HostReply::Found(FindResult::default()),
        other => panic!("unexpected host request from viewers panel: {other:?}"),
    });
    let (outcome, _) = engine::run(
        viewers().wasm,
        &panel(Some("refresh")),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Panel(view)) = outcome else {
        panic!("expected panel view, got {outcome:?}");
    };
    view.validate().unwrap();
    assert_eq!(seen.borrow().len(), 4);
    assert!(view.nodes.iter().any(|n| matches!(
        n,
        Node::Button { id, label } if id == "refresh" && label == "Refresh"
    )));
    let debug = format!("{view:?}");
    assert!(debug.contains(&nb));
    assert!(debug.contains(&pdf));
}

/// The viewers' table scan is calibrated to finish, or stop at its work limit,
/// well inside this share of the default 50M fuel: a different compiler version
/// changes the instruction count of the guest, and the margin absorbs that.
const TABLE_FUEL: u64 = 35_000_000;

fn table_limits() -> Limits {
    Limits {
        fuel: TABLE_FUEL,
        ..Limits::default()
    }
}

#[test]
fn table_fuel_ceiling_leaves_margin_below_the_default() {
    assert!(TABLE_FUEL * 10 <= Limits::default().fuel * 8);
}

/// Table inputs that make a scan expensive per byte, field or record all stop
/// (or finish) inside the ceiling, whatever they are made of.
#[test]
fn viewers_wasm_table_scan_stays_within_fuel_for_every_dense_shape() {
    let cap = 512 * 1024;
    let repeat = |head: &str, piece: &str, tail: &str| {
        let mut text = String::from(head);
        while text.len() + piece.len() + tail.len() <= cap {
            text.push_str(piece);
        }
        text.push_str(tail);
        text
    };
    let shapes = [
        ("blank lines", repeat("a\n", "\n", "")),
        ("empty fields", repeat("a,b\n", ",\n", "")),
        ("one record of empty fields", repeat("a\n", ",", "\n")),
        ("empty quoted fields", repeat("a,b\n", "\"\",\"\"\n", "")),
        (
            "quoted rows",
            repeat("a,b,c\n", "\"x\",\"yy\",\"zzz\"\n", ""),
        ),
        (
            "single digits",
            repeat("a,b,c,d,e,f,g,h\n", "1,2,3,4,5,6,7,8\n", ""),
        ),
        (
            "long rows",
            repeat("a\n", &format!("{}\n", "x".repeat(79)), ""),
        ),
        ("one huge field", repeat("a\n", "xxxxxxxx", "\n")),
        ("one huge quoted field", repeat("a\n\"", "xxxxxxxx", "\"\n")),
        ("wide header", repeat("", "a,", "a\n1\n")),
        (
            "wide rows",
            format!(
                "{}end\n{}",
                "h,".repeat(1_000),
                format!("{}end\n", "v,".repeat(1_000)).repeat(30)
            ),
        ),
        (
            "wide header with short rows",
            format!("{}end\n{}", "h,".repeat(3_000), "v\n".repeat(400)),
        ),
    ];
    for (name, csv) in shapes {
        assert!(csv.len() <= cap, "{name}: {} bytes", csv.len());
        for start_row in [0, 1_000_000] {
            let bytes = csv.clone().into_bytes();
            let (bridge, _) = mock(move |_| HostReply::File(bytes.clone().into()));
            let (outcome, _) = engine::run(
                viewers().wasm,
                &tool(
                    "table_read",
                    &[
                        ("path", Value::Str("dense.csv".into())),
                        ("start_row", Value::Int(start_row)),
                        ("max_rows", Value::Int(5)),
                    ],
                ),
                table_limits(),
                bridge,
            );
            assert!(
                !matches!(outcome, Err(EngineError::OutOfFuel(_))),
                "{name} (start_row {start_row}) ran out of fuel: {outcome:?}"
            );
        }
    }
}

#[test]
fn viewers_wasm_handles_denial_encrypted_pdf_and_large_table_within_fuel() {
    // Host denial reaches the caller with the typed `denied` code.
    let msg = unique("denied");
    let failure = HostFailure {
        code: HostErrorCode::Denied,
        message: msg.clone(),
    };
    let (bridge, _) = mock(move |_| HostReply::Failed(failure.clone()));
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool("pdf_read", &[("path", Value::Str("locked.pdf".into()))]),
        Limits::default(),
        bridge,
    );
    assert_eq!(
        outcome.unwrap(),
        Outcome::Failed(GuestError::new("denied", msg))
    );

    // Encrypted PDF reports encrypted=true and zero extractable pages without leaking ciphertext.
    let secret = unique("ciphertext");
    let enc_stream = format!("BT ({secret}) Tj ET");
    let enc_pdf = format!(
        "%PDF-1.6\n\
         1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
         2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
         3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>\nendobj\n\
         4 0 obj\n<< /Length {} >>\nstream\n{enc_stream}\nendstream\nendobj\n\
         5 0 obj\n<< /Filter /Standard /V 4 /R 4 >>\nendobj\n\
         trailer\n<< /Size 6 /Root 1 0 R /Encrypt 5 0 R >>\n%%EOF\n",
        enc_stream.len()
    );
    let (bridge, _) = mock(move |_| HostReply::File(enc_pdf.as_bytes().to_vec().into()));
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool("pdf_read", &[("path", Value::Str("secret.pdf".into()))]),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.contains("encrypted: true"), "{}", output.text);
    assert!(
        output.text.contains("extractable_text_pages: 0"),
        "{}",
        output.text
    );
    assert!(!output.text.contains(&secret));

    // A ~512 KiB CSV (matching the gateway ReadFile cap) completes cleanly within
    // `TABLE_FUEL`, well under the default 50M WASM fuel limit, including
    // paginating all the way to the last rows.
    let mut big_csv = String::from("a,b,c\n");
    for i in 0..15_000 {
        let row = format!("{i},\"row {i}, quoted\",value_{i}\n");
        if big_csv.len() + row.len() > 512 * 1024 {
            break;
        }
        big_csv.push_str(&row);
    }
    let total_rows = big_csv.lines().count() - 1;
    assert!(total_rows > 10_000, "expected >10k rows, got {total_rows}");

    let big_csv_first = big_csv.clone();
    let (bridge, _) = mock(move |_| HostReply::File(big_csv_first.as_bytes().to_vec().into()));
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool(
            "table_read",
            &[
                ("path", Value::Str("large.csv".into())),
                ("start_row", Value::Int(10)),
                ("max_rows", Value::Int(5)),
            ],
        ),
        table_limits(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output within fuel limit, got {outcome:?}");
    };
    assert!(
        output
            .text
            .contains("| 10 | 10 | row 10, quoted | value_10 |")
    );
    assert!(
        output
            .text
            .contains(&format!("Rows: {total_rows} total (showing 10..15)")),
        "{}",
        output.text
    );

    // Reading the final rows of the ~512 KiB CSV (well past the old 2,852 scan stop)
    // must also succeed cleanly within `TABLE_FUEL`.
    let tail_start = (total_rows - 3) as i64;
    let last_idx = total_rows - 1;
    let (bridge, _) = mock(move |_| HostReply::File(big_csv.as_bytes().to_vec().into()));
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool(
            "table_read",
            &[
                ("path", Value::Str("large.csv".into())),
                ("start_row", Value::Int(tail_start)),
                ("max_rows", Value::Int(5)),
            ],
        ),
        table_limits(),
        bridge,
    );
    let Ok(Outcome::Tool(tail_output)) = outcome else {
        panic!("expected tail page within fuel limit, got {outcome:?}");
    };
    assert!(
        tail_output.text.contains(&format!(
            "| {last_idx} | {last_idx} | row {last_idx}, quoted | value_{last_idx} |"
        )),
        "{}",
        tail_output.text
    );

    // Gateway `too_large` (e.g. >512 KiB) propagates cleanly with typed code.
    let too_large = HostFailure {
        code: HostErrorCode::TooLarge,
        message: "the file exceeds 512 KiB".into(),
    };
    let (bridge, _) = mock(move |_| HostReply::Failed(too_large.clone()));
    let (outcome, _) = engine::run(
        viewers().wasm,
        &tool("pdf_read", &[("path", Value::Str("big.pdf".into()))]),
        Limits::default(),
        bridge,
    );
    assert_eq!(
        outcome.unwrap(),
        Outcome::Failed(GuestError::new("too_large", "the file exceeds 512 KiB"))
    );
}

#[test]
fn viewers_wasm_table_pagination_follows_cursors_to_last_row() {
    let mut csv = String::from("a,b,c,d,e,f,g,h\n");
    for i in 0..10_000usize {
        if i == 9_000 {
            csv.push_str("9,0,0,0,9,0,0,0\n");
        } else if i == 9_999 {
            csv.push_str("9,9,9,9,9,9,9,9\n");
        } else {
            csv.push_str("1,0,1,0,1,0,1,0\n");
        }
    }
    let csv_bytes = csv.into_bytes();
    assert!(csv_bytes.len() <= 512 * 1024);

    let parse_continuation = |text: &str| -> Option<(i64, String)> {
        let cursor_marker = "cursor=\"";
        let cursor_start = text.find(cursor_marker)? + cursor_marker.len();
        let cursor = text[cursor_start..].split('"').next()?.to_string();
        let start_marker = "start_row=";
        let start_pos = text.rfind(start_marker)? + start_marker.len();
        let start_row: i64 = text[start_pos..]
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()?;
        Some((start_row, cursor))
    };

    // 1. Direct jump to row 9,000 (which used to strand permanently after ~8,100 rows).
    let run_table = |bytes: Vec<u8>, extra: &[(&str, Value)]| -> Outcome {
        let mut call_args = vec![("path", Value::Str("short.csv".into()))];
        call_args.extend_from_slice(extra);
        let (bridge, _) = mock(move |_| HostReply::File(bytes.clone().into()));
        let (outcome, _) = engine::run(
            viewers().wasm,
            &tool("table_read", &call_args),
            table_limits(),
            bridge,
        );
        outcome.unwrap_or_else(|e| panic!("WASM execution failed: {e:?}"))
    };

    let Outcome::Tool(first) = run_table(
        csv_bytes.clone(),
        &[
            ("start_row", Value::Int(9_000)),
            ("max_rows", Value::Int(1)),
        ],
    ) else {
        panic!("expected tool output for first jump request");
    };
    assert!(
        first
            .text
            .contains("was not reached before the scan work limit"),
        "{}",
        first.text
    );
    let (next_start, cursor) = parse_continuation(&first.text)
        .unwrap_or_else(|| panic!("missing cursor in:\n{}", first.text));
    assert_eq!(next_start, 9_000);

    let Outcome::Tool(jump_done) = run_table(
        csv_bytes.clone(),
        &[
            ("start_row", Value::Int(next_start)),
            ("max_rows", Value::Int(1)),
            ("cursor", Value::Str(cursor.clone())),
        ],
    ) else {
        panic!("expected tool output for resumed jump request");
    };
    assert!(
        jump_done
            .text
            .contains("Rows: 10000 total (showing 9000..9001)"),
        "{}",
        jump_done.text
    );
    assert!(
        jump_done
            .text
            .contains("| 9000 | 9 | 0 | 0 | 0 | 9 | 0 | 0 | 0 |"),
        "{}",
        jump_done.text
    );
    assert!(!jump_done.text.contains("work limit"), "{}", jump_done.text);

    // Nonfinal resumed page preserves a cursor even when the scan reached EOF.
    let (after_jump_start, after_jump_cursor) = parse_continuation(&jump_done.text)
        .unwrap_or_else(|| panic!("missing cursor for row 9001 in:\n{}", jump_done.text));
    assert_eq!(after_jump_start, 9_001);
    let Outcome::Tool(next_row) = run_table(
        csv_bytes.clone(),
        &[
            ("start_row", Value::Int(after_jump_start)),
            ("max_rows", Value::Int(1)),
            ("cursor", Value::Str(after_jump_cursor)),
        ],
    ) else {
        panic!("expected tool output for row 9001 resume request");
    };
    assert!(
        next_row
            .text
            .contains("Rows: 10000 total (showing 9001..9002)"),
        "{}",
        next_row.text
    );
    assert!(
        next_row
            .text
            .contains("| 9001 | 1 | 0 | 1 | 0 | 1 | 0 | 1 | 0 |"),
        "{}",
        next_row.text
    );
    assert!(!next_row.text.contains("work limit"), "{}", next_row.text);

    // 2. Modified file rejects the previously issued cursor with a typed error.
    let mut modified = csv_bytes.clone();
    let flip_at = modified.len() - 3;
    modified[flip_at] = b'8';
    let Outcome::Failed(stale) = run_table(modified, &[("cursor", Value::Str(cursor))]) else {
        panic!("expected failure for stale cursor");
    };
    assert_eq!(stale.code, "invalid_argument");

    // 3. Follow continuations from row 0 all the way to the last row (9,999).
    let mut cur_start = 0i64;
    let mut cur_cursor: Option<String> = None;
    let mut covered_end = 0usize;
    let mut reached_last = false;
    for _ in 0..64 {
        let mut extra = vec![
            ("start_row", Value::Int(cur_start)),
            ("max_rows", Value::Int(500)),
        ];
        if let Some(ref c) = cur_cursor {
            extra.push(("cursor", Value::Str(c.clone())));
        }
        let Outcome::Tool(page) = run_table(csv_bytes.clone(), &extra) else {
            panic!("expected tool output at start_row={cur_start}");
        };
        let showing = page
            .text
            .split("(showing ")
            .nth(1)
            .and_then(|r| r.split(')').next())
            .unwrap_or_else(|| panic!("missing showing range:\n{}", page.text));
        let (begin, end) = showing.split_once("..").unwrap();
        let begin: usize = begin.parse().unwrap();
        let end: usize = end.parse().unwrap();
        assert_eq!(begin, covered_end, "gap or overlap in WASM pagination");
        covered_end = end;
        if end == 10_000 {
            assert!(
                page.text
                    .contains("| 9999 | 9 | 9 | 9 | 9 | 9 | 9 | 9 | 9 |"),
                "{}",
                page.text
            );
            assert!(!page.text.contains("cursor="), "{}", page.text);
            reached_last = true;
            break;
        }
        let (ns, nc) = parse_continuation(&page.text)
            .unwrap_or_else(|| panic!("missing cursor at row {end}:\n{}", page.text));
        cur_start = ns;
        cur_cursor = Some(nc);
    }
    assert!(
        reached_last,
        "did not reach row 9,999 in WASM (stopped at {covered_end})"
    );
}

#[test]
fn viewers_wasm_table_cursor_resume_reads_long_row_within_fuel() {
    let mut csv = String::from("a,b\n");
    for _ in 0..20 {
        csv.push_str("1,2\n");
    }
    csv.push_str(&"x".repeat(370_000));
    csv.push_str(",2\n");
    let csv_bytes = csv.into_bytes();
    assert!(csv_bytes.len() <= 512 * 1024);

    let run_table = |bytes: Vec<u8>, extra: &[(&str, Value)]| -> Outcome {
        let mut call_args = vec![("path", Value::Str("long_row.csv".into()))];
        call_args.extend_from_slice(extra);
        let (bridge, _) = mock(move |_| HostReply::File(bytes.clone().into()));
        let (outcome, _) = engine::run(
            viewers().wasm,
            &tool("table_read", &call_args),
            table_limits(),
            bridge,
        );
        outcome.unwrap_or_else(|e| panic!("WASM execution failed: {e:?}"))
    };

    let Outcome::Tool(first) = run_table(csv_bytes.clone(), &[]) else {
        panic!("expected tool output for initial long-row request");
    };
    assert!(
        first
            .text
            .contains("Rows: 20+ (row count stopped at work limit) total (showing 0..20)"),
        "{}",
        first.text
    );
    let cursor_marker = "cursor=\"";
    let cursor_start = first
        .text
        .find(cursor_marker)
        .unwrap_or_else(|| panic!("missing cursor in:\n{}", first.text))
        + cursor_marker.len();
    let cursor = first.text[cursor_start..].split('"').next().unwrap();

    let Outcome::Tool(resumed) = run_table(
        csv_bytes,
        &[
            ("start_row", Value::Int(20)),
            ("cursor", Value::Str(cursor.to_string())),
        ],
    ) else {
        panic!("expected tool output for resumed long-row request");
    };
    assert!(
        resumed.text.contains("Rows: 21 total (showing 20..21)"),
        "{}",
        resumed.text
    );
    assert!(
        resumed.text.contains("... (370000 bytes) | 2 |"),
        "{}",
        resumed.text
    );
    assert!(
        !resumed.text.contains("too large to scan"),
        "{}",
        resumed.text
    );
    assert!(!resumed.text.contains("cursor="), "{}", resumed.text);
}

#[test]
fn browser_required_capabilities_gate_browser_and_use_secret() {
    assert_eq!(
        required_capabilities(&HostRequest::Browser(BrowserRequest::OpenSession)),
        &[Capability::Browser]
    );
    assert_eq!(
        required_capabilities(&HostRequest::Browser(BrowserRequest::OpenAndNavigate {
            url: "https://example.org".into(),
        })),
        &[Capability::Browser]
    );
    assert_eq!(
        required_capabilities(&HostRequest::Browser(BrowserRequest::Navigate {
            session_id: "s".into(),
            url: "https://example.org".into(),
        })),
        &[Capability::Browser]
    );
    assert_eq!(
        required_capabilities(&HostRequest::Browser(BrowserRequest::FillSecret {
            session_id: "s".into(),
            origin: "https://example.org".into(),
            selector: "#pw".into(),
            credential_name: "cred".into(),
        })),
        &[Capability::Browser, Capability::UseSecret]
    );
}

#[test]
fn bundled_browser_wasm_navigates_snapshots_interacts_and_renders_panel() {
    let browser = builtin("agent206.browser").unwrap().unwrap();
    assert_eq!(browser.manifest.capabilities, [Capability::Browser].into());
    for tool_spec in &browser.manifest.tools {
        assert_eq!(
            tool_spec.capabilities,
            [Capability::Browser].into(),
            "tool `{}` must require Browser capability",
            tool_spec.name
        );
    }

    let session_id = unique("br-");
    let url = format!("https://{}.example/app", unique("site"));
    let origin = url.rsplit_once('/').unwrap().0.to_owned();
    let state: std::rc::Rc<std::cell::RefCell<BTreeMap<String, Vec<u8>>>> = Default::default();

    let sid_for_nav = session_id.clone();
    let url_for_nav = url.clone();
    let origin_for_nav = origin.clone();
    let state_nav = std::rc::Rc::clone(&state);
    let (bridge, seen) = mock(move |request| match request {
        HostRequest::Browser(BrowserRequest::OpenAndNavigate { url }) => {
            HostReply::Browser(BrowserReply::Navigated(BrowserNavigation {
                session_id: sid_for_nav.clone(),
                url: url.clone(),
                origin: origin_for_nav.clone(),
                title: "Challenge".into(),
                stop_reason: Some(BrowserStopReason::CaptchaRequired),
                stop_detail: Some("Cloudflare Turnstile widget detected".into()),
            }))
        }
        HostRequest::StateGet { key } => {
            HostReply::State(state_nav.borrow().get(key).cloned().map(Into::into))
        }
        HostRequest::StatePut { key, value } => {
            match value {
                Some(v) => state_nav.borrow_mut().insert(key.clone(), v.to_vec()),
                None => state_nav.borrow_mut().remove(key),
            };
            HostReply::Done
        }
        _ => HostReply::Failed(HostFailure {
            code: HostErrorCode::Unsupported,
            message: "unexpected".into(),
        }),
    });

    let (outcome, _) = engine::run(
        browser.wasm,
        &tool("browser_navigate", &[("url", Value::Str(url_for_nav))]),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Tool(output)) = outcome else {
        panic!("expected tool output, got {outcome:?}");
    };
    assert!(output.text.contains(&session_id));
    assert!(output.text.contains("STOP [captcha_required]"));
    assert!(output.text.contains("Cloudflare Turnstile"));
    assert!(seen.borrow().iter().any(|r| matches!(
        r,
        HostRequest::Browser(BrowserRequest::OpenAndNavigate { .. })
    )));
    assert!(
        !seen
            .borrow()
            .iter()
            .any(|r| matches!(r, HostRequest::Browser(BrowserRequest::OpenSession))),
        "initial navigation must use atomic OpenAndNavigate rather than OpenSession"
    );

    // Navigating with an existing session_id reuses it via BrowserRequest::Navigate.
    let origin_reuse = origin.clone();
    let state_reuse = std::rc::Rc::clone(&state);
    let (reuse_bridge, reuse_seen) = mock(move |request| match request {
        HostRequest::Browser(BrowserRequest::Navigate { session_id, url }) => {
            HostReply::Browser(BrowserReply::Navigated(BrowserNavigation {
                session_id: session_id.clone(),
                url: url.clone(),
                origin: origin_reuse.clone(),
                title: "Docs".into(),
                stop_reason: None,
                stop_detail: None,
            }))
        }
        HostRequest::StateGet { key } => {
            HostReply::State(state_reuse.borrow().get(key).cloned().map(Into::into))
        }
        HostRequest::StatePut { key, value } => {
            match value {
                Some(v) => state_reuse.borrow_mut().insert(key.clone(), v.to_vec()),
                None => state_reuse.borrow_mut().remove(key),
            };
            HostReply::Done
        }
        _ => HostReply::Failed(HostFailure {
            code: HostErrorCode::Unsupported,
            message: "unexpected".into(),
        }),
    });
    let (reuse_outcome, _) = engine::run(
        browser.wasm,
        &tool(
            "browser_navigate",
            &[
                ("session_id", Value::Str(session_id.clone())),
                ("url", Value::Str(format!("{origin}/docs"))),
            ],
        ),
        Limits::default(),
        reuse_bridge,
    );
    assert!(matches!(reuse_outcome, Ok(Outcome::Tool(_))));
    assert!(reuse_seen.borrow().iter().any(|r| matches!(
        r,
        HostRequest::Browser(BrowserRequest::Navigate { session_id: s, .. }) if s == &session_id
    )));

    // Overview panel renders the tracked session and closes it on `close-all`.
    let state_panel = std::rc::Rc::clone(&state);
    let (panel_bridge, panel_seen) = mock(move |request| match request {
        HostRequest::StateGet { key } => {
            HostReply::State(state_panel.borrow().get(key).cloned().map(Into::into))
        }
        HostRequest::StatePut { key, value } => {
            match value {
                Some(v) => state_panel.borrow_mut().insert(key.clone(), v.to_vec()),
                None => state_panel.borrow_mut().remove(key),
            };
            HostReply::Done
        }
        HostRequest::Browser(BrowserRequest::CloseSession { session_id }) => {
            HostReply::Browser(BrowserReply::SessionClosed {
                session_id: session_id.clone(),
            })
        }
        _ => HostReply::Failed(HostFailure {
            code: HostErrorCode::Unsupported,
            message: "unexpected".into(),
        }),
    });
    let (panel_out, _) = engine::run(browser.wasm, &panel(None), Limits::default(), panel_bridge);
    let Ok(Outcome::Panel(view)) = panel_out else {
        panic!("expected panel view, got {panel_out:?}");
    };
    assert!(view.nodes.iter().any(|n| matches!(
        n,
        Node::Button { id, .. } if id == "close-all"
    )));
    assert!(
        panel_seen
            .borrow()
            .iter()
            .any(|r| matches!(r, HostRequest::StateGet { .. }))
    );

    // Clicking `close-all` invokes BrowserRequest::CloseSession on the tracked session.
    let state_close = std::rc::Rc::clone(&state);
    let (close_bridge, close_seen) = mock(move |request| match request {
        HostRequest::StateGet { key } => {
            HostReply::State(state_close.borrow().get(key).cloned().map(Into::into))
        }
        HostRequest::StatePut { key, value } => {
            match value {
                Some(v) => state_close.borrow_mut().insert(key.clone(), v.to_vec()),
                None => state_close.borrow_mut().remove(key),
            };
            HostReply::Done
        }
        HostRequest::Browser(BrowserRequest::CloseSession { session_id }) => {
            HostReply::Browser(BrowserReply::SessionClosed {
                session_id: session_id.clone(),
            })
        }
        _ => HostReply::Failed(HostFailure {
            code: HostErrorCode::Unsupported,
            message: "unexpected".into(),
        }),
    });
    let (closed_panel, _) = engine::run(
        browser.wasm,
        &panel(Some("close-all")),
        Limits::default(),
        close_bridge,
    );
    assert!(matches!(closed_panel, Ok(Outcome::Panel(_))));
    assert!(close_seen.borrow().iter().any(|r| matches!(
        r,
        HostRequest::Browser(BrowserRequest::CloseSession { session_id: s }) if s == &session_id
    )));
}

#[test]
fn bundled_browser_wasm_failed_initial_navigate_never_opens_or_records_session() {
    let browser = builtin("agent206.browser").unwrap().unwrap();
    let (bridge, seen) = mock(|request| match request {
        HostRequest::Browser(BrowserRequest::OpenAndNavigate { .. }) => {
            HostReply::Failed(HostFailure {
                code: HostErrorCode::Denied,
                message: "destination resolves to a private, reserved or local address".into(),
            })
        }
        other => panic!("unexpected host call on failed initial navigate: {other:?}"),
    });
    let (outcome, _) = engine::run(
        browser.wasm,
        &tool(
            "browser_navigate",
            &[("url", Value::Str("http://127.0.0.1/admin".into()))],
        ),
        Limits::default(),
        bridge,
    );
    let Ok(Outcome::Failed(err)) = outcome else {
        panic!("expected failure, got {outcome:?}");
    };
    assert_eq!(err.code, "denied");
    assert_eq!(
        *seen.borrow(),
        vec![HostRequest::Browser(BrowserRequest::OpenAndNavigate {
            url: "http://127.0.0.1/admin".into(),
        })]
    );
}

#[test]
fn bundled_browser_wasm_propagates_host_denial() {
    let browser = builtin("agent206.browser").unwrap().unwrap();
    let msg = unique("browser-denied");
    let failure = HostFailure {
        code: HostErrorCode::Denied,
        message: msg.clone(),
    };
    let (bridge, _) = mock(move |_| HostReply::Failed(failure.clone()));
    let (outcome, _) = engine::run(
        browser.wasm,
        &tool(
            "browser_click",
            &[
                ("session_id", Value::Str("br-1".into())),
                ("selector", Value::Str("#btn".into())),
            ],
        ),
        Limits::default(),
        bridge,
    );
    assert_eq!(
        outcome.unwrap(),
        Outcome::Failed(GuestError::new("denied", msg))
    );
}

#[test]
fn bundled_swarm_extension_runs_tools_and_panel_over_state_only() {
    let swarm = builtin("agent206.swarm").unwrap().unwrap();
    assert!(swarm.manifest.capabilities.is_empty());
    assert_eq!(swarm.manifest.tools.len(), 5);
    assert_eq!(swarm.manifest.panels.len(), 1);
    assert!(
        swarm
            .manifest
            .tools
            .iter()
            .all(|t| t.capabilities.is_empty())
    );
    assert!(swarm.manifest.panels[0].capabilities.is_empty());
    for name in ["swarm_init", "swarm_post", "swarm_status"] {
        let spec = swarm.manifest.tool(name).unwrap();
        assert!(spec.side_effects, "{name} must declare side_effects");
        assert!(spec.whole_output, "{name} must declare whole_output");
    }
    for name in ["swarm_read", "swarm_list"] {
        let spec = swarm.manifest.tool(name).unwrap();
        assert!(!spec.side_effects, "{name} must stay read-only");
        assert!(spec.whole_output, "{name} must declare whole_output");
    }

    let state = std::rc::Rc::new(std::cell::RefCell::new(BTreeMap::<String, Vec<u8>>::new()));
    let run_swarm = |invocation: &Invocation| -> (Outcome, Vec<HostRequest>) {
        let store = std::rc::Rc::clone(&state);
        let (bridge, seen) = mock(move |request| match request {
            HostRequest::StateGet { key } => {
                HostReply::State(store.borrow().get(key).cloned().map(Into::into))
            }
            HostRequest::StatePut { key, value } => {
                let mut map = store.borrow_mut();
                match value {
                    Some(bytes) => map.insert(key.clone(), bytes.to_vec()),
                    None => map.remove(key),
                };
                HostReply::Done
            }
            other => panic!("agent206.swarm made unexpected non-state host call: {other:?}"),
        });
        let (outcome, _) = engine::run(swarm.wasm, invocation, Limits::default(), bridge);
        let requests = seen.borrow().clone();
        (outcome.expect("engine outcome"), requests)
    };
    let run_tool = |name: &str, args: &[(&str, Value)]| -> serde_json::Value {
        let spec = swarm.manifest.tool(name).unwrap();
        let invocation = tool(name, args);
        if let Call::Tool { args, .. } = &invocation.call {
            check_args(spec, args).unwrap();
        }
        let (outcome, requests) = run_swarm(&invocation);
        assert!(requests.iter().all(|r| matches!(
            r,
            HostRequest::StateGet { .. } | HostRequest::StatePut { .. }
        )));
        let Outcome::Tool(output) = outcome else {
            panic!("expected tool output for {name}, got {outcome:?}");
        };
        serde_json::from_str(&output.text).unwrap()
    };

    let board_a = format!("b{}", std::process::id() % 10000);
    let board_b = format!("z{}", std::process::id() % 10000);
    let goal_a = unique("goal");
    let msg_text = format!("@worker-1 check {}", unique("item"));

    // 1. Initialize two boards.
    let init_a = run_tool(
        "swarm_init",
        &[
            ("board", Value::Str(board_a.clone())),
            ("title", Value::Str("Swarm Alpha".into())),
            ("goal", Value::Str(goal_a.clone())),
            (
                "members",
                Value::List(vec![
                    Value::Str("coordinator".into()),
                    Value::Map(
                        [
                            ("name".into(), Value::Str("worker-1".into())),
                            ("role".into(), Value::Str("builder".into())),
                        ]
                        .into(),
                    ),
                ]),
            ),
        ],
    );
    assert_eq!(init_a["created"], true);
    assert_eq!(init_a["member_count"], 2);

    let init_b = run_tool(
        "swarm_init",
        &[
            ("board", Value::Str(board_b.clone())),
            ("title", Value::Str("Swarm Beta".into())),
            ("goal", Value::Str("Verify release".into())),
        ],
    );
    assert_eq!(init_b["created"], true);

    // 2. Post messages and verify monotonic seq + mention extraction.
    let p1 = run_tool(
        "swarm_post",
        &[
            ("board", Value::Str(board_a.clone())),
            ("author", Value::Str("coordinator".into())),
            ("text", Value::Str(msg_text.clone())),
        ],
    );
    assert_eq!(p1["seq"], 1);
    assert_eq!(p1["mentions"], serde_json::json!(["worker-1"]));

    let p2 = run_tool(
        "swarm_post",
        &[
            ("board", Value::Str(board_a.clone())),
            ("author", Value::Str("worker-1".into())),
            ("text", Value::Str("broadcast @all ready".into())),
        ],
    );
    assert_eq!(p2["seq"], 2);

    // 3. Read with cursor, exact seqs, and mention filter.
    let read_since = run_tool(
        "swarm_read",
        &[
            ("board", Value::Str(board_a.clone())),
            ("since", Value::Int(1)),
        ],
    );
    assert_eq!(read_since["head_seq"], 2);
    assert_eq!(read_since["oldest_seq"], 1);
    assert_eq!(read_since["gap"], false);
    assert_eq!(read_since["messages"].as_array().unwrap().len(), 1);
    assert_eq!(read_since["messages"][0]["seq"], 2);

    let read_mention = run_tool(
        "swarm_read",
        &[
            ("board", Value::Str(board_a.clone())),
            ("mention", Value::Str("worker-1".into())),
        ],
    );
    assert_eq!(read_mention["messages"].as_array().unwrap().len(), 2);

    let read_seqs = run_tool(
        "swarm_read",
        &[
            ("board", Value::Str(board_a.clone())),
            ("seqs", Value::List(vec![Value::Int(2), Value::Int(1)])),
        ],
    );
    assert_eq!(read_seqs["messages"][0]["seq"], 1);
    assert_eq!(read_seqs["messages"][1]["seq"], 2);

    // 4. Update roster and task status (compact ack), then query read-only.
    let st = run_tool(
        "swarm_status",
        &[
            ("board", Value::Str(board_a.clone())),
            ("member", Value::Str("worker-1".into())),
            ("state", Value::Str("working".into())),
            ("task_id", Value::Str("compile-wasm".into())),
            ("task_status", Value::Str("in_progress".into())),
            ("summary", Value::Str("building release target".into())),
        ],
    );
    assert_eq!(st["updated"], true);
    assert_eq!(st["member"]["name"], "worker-1");
    assert_eq!(st["member"]["state"], "working");
    assert_eq!(st["task"]["id"], "compile-wasm");
    assert_eq!(st["task"]["status"], "in_progress");
    assert!(st.get("members").is_none());
    assert!(st.get("tasks").is_none());

    let queried = run_tool("swarm_status", &[("board", Value::Str(board_a.clone()))]);
    assert_eq!(queried["truncated"], false);
    assert_eq!(queried["tasks"][0]["id"], "compile-wasm");
    assert_eq!(queried["tasks"][0]["status"], "in_progress");

    let list = run_tool("swarm_list", &[]);
    assert_eq!(list["boards"].as_array().unwrap().len(), 2);

    // 5. Render overview panel and switch to board_b via UiEvent.
    let (panel_outcome, _) = run_swarm(&panel(None));
    let Outcome::Panel(view1) = panel_outcome else {
        panic!("expected panel view, got {panel_outcome:?}");
    };
    view1.validate().unwrap();

    let switch_id = format!("select-{board_b}");
    let (panel_switched, _) = run_swarm(&panel(Some(&switch_id)));
    let Outcome::Panel(view2) = panel_switched else {
        panic!("expected panel view, got {panel_switched:?}");
    };
    view2.validate().unwrap();
    assert!(view2.nodes.iter().any(|n| matches!(
        n,
        Node::Section { title: Some(title), .. } if title == &format!("Swarm Beta ({board_b})")
    )));

    // 6. Missing board returns typed guest `not_found`.
    let (missing, _) = run_swarm(&tool(
        "swarm_read",
        &[("board", Value::Str("no-such-board".into()))],
    ));
    assert!(matches!(
        missing,
        Outcome::Failed(GuestError { ref code, .. }) if code == "not_found"
    ));

    // 7. Host state quota failure propagates intact as typed `budget`.
    let (budget_bridge, _) = mock(|request| match request {
        HostRequest::StateGet { .. } => HostReply::State(None),
        HostRequest::StatePut { .. } => HostReply::Failed(HostFailure {
            code: HostErrorCode::Budget,
            message: "extension state quota is full".into(),
        }),
        other => panic!("unexpected host request: {other:?}"),
    });
    let (budget_outcome, _) = engine::run(
        swarm.wasm,
        &tool(
            "swarm_init",
            &[
                ("board", Value::Str("quota-test".into())),
                ("title", Value::Str("Quota".into())),
                ("goal", Value::Str("Test budget propagation".into())),
            ],
        ),
        Limits::default(),
        budget_bridge,
    );
    assert!(matches!(
        budget_outcome,
        Ok(Outcome::Failed(GuestError { ref code, .. })) if code == "budget"
    ));

    // 8. Large reads (8 x 8 KiB messages) paginate cleanly inside the output cap.
    let big_board = format!("big{}", std::process::id() % 10000);
    run_tool(
        "swarm_init",
        &[
            ("board", Value::Str(big_board.clone())),
            ("title", Value::Str("Big".into())),
            ("goal", Value::Str("Test JSON pagination".into())),
        ],
    );
    let body = "z".repeat(8192);
    for _ in 0..8 {
        run_tool(
            "swarm_post",
            &[
                ("board", Value::Str(big_board.clone())),
                ("author", Value::Str("worker-1".into())),
                ("text", Value::Str(body.clone())),
            ],
        );
    }
    let page1 = run_tool(
        "swarm_read",
        &[
            ("board", Value::Str(big_board.clone())),
            ("since", Value::Int(0)),
        ],
    );
    assert_eq!(page1["truncated"], true);
    let next = page1["next_since"].as_i64().unwrap();
    let page2 = run_tool(
        "swarm_read",
        &[
            ("board", Value::Str(big_board)),
            ("since", Value::Int(next)),
        ],
    );
    assert_eq!(page2["truncated"], false);
    let total =
        page1["messages"].as_array().unwrap().len() + page2["messages"].as_array().unwrap().len();
    assert_eq!(total, 8);

    // 9. Large status board (128 x 512-byte tasks) keeps update acks compact and
    // paginates status queries cleanly under the 64 KiB gateway output cap.
    let status_board = format!("st{}", std::process::id() % 10000);
    run_tool(
        "swarm_init",
        &[
            ("board", Value::Str(status_board.clone())),
            ("title", Value::Str("Large Status".into())),
            ("goal", Value::Str("Test status pagination".into())),
        ],
    );
    for i in 0..128usize {
        let task_id = format!("t-{i:03}");
        let prefix = format!("task-{i:03}:");
        let summary = format!("{prefix}{}", "s".repeat(512 - prefix.len()));
        let ack = run_tool(
            "swarm_status",
            &[
                ("board", Value::Str(status_board.clone())),
                ("task_id", Value::Str(task_id.clone())),
                ("task_status", Value::Str("in_progress".into())),
                ("summary", Value::Str(summary)),
            ],
        );
        assert_eq!(ack["updated"], true);
        assert_eq!(ack["task"]["id"], task_id);
        assert_eq!(ack["task_count"], i + 1);
    }
    let mut cursor: Option<String> = None;
    let mut recovered = Vec::new();
    let mut status_pages = 0usize;
    loop {
        status_pages += 1;
        let mut params = vec![("board", Value::Str(status_board.clone()))];
        if let Some(ref c) = cursor {
            params.push(("cursor", Value::Str(c.clone())));
        }
        let page = run_tool("swarm_status", &params);
        assert_eq!(page["task_count"], 128);
        for task in page["tasks"].as_array().unwrap() {
            recovered.push(task["id"].as_str().unwrap().to_string());
        }
        if page["truncated"].as_bool().unwrap() {
            cursor = Some(page["next_cursor"].as_str().unwrap().to_string());
        } else {
            assert!(page.get("next_cursor").is_none());
            break;
        }
    }
    assert!(status_pages >= 2);
    assert_eq!(recovered.len(), 128);
    assert_eq!(recovered.first().map(String::as_str), Some("t-000"));
    assert_eq!(recovered.last().map(String::as_str), Some("t-127"));
}
