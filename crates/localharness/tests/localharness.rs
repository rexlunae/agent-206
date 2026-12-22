//! Deterministic integration tests for `a206-localharness` (`INT-019`, `ENV-007`).
#![forbid(unsafe_code)]

use a206_core::{
    ApprovalDecision, ApprovalRequest, Catalog, CodingBackend, Command, ErrorKind, ErrorReport,
    Event, EventKind, Id, Message, Mode, ModelInfo, ModelKey, Reply, Role, RunState, Settings,
    Snapshot, Thread, ToolCall, ToolCallState,
};
use a206_localharness::bridge::{BackendError, BridgeConfig, HarnessBackend};
use a206_localharness::proto::{
    CancelTurnRequest, CreateSessionRequest, GetSessionRequest, HarnessRequest, HarnessResult,
    InitializeRequest, ListSessionsRequest, ResolveApprovalRequest, SendTurnRequest,
    ShutdownRequest, TurnEvent, WireRequest, WireServerMessage,
};
use a206_localharness::stdio::{StdioFraming, read_frame, serve_io, serve_stdio, write_frame};
use a206_localharness::ws::{BoundWsServer, TOKEN_HEADER};
use a206_localharness::{LocalHarnessError, PROTOCOL_VERSION};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::{
    self, Message as WsMessage, client::IntoClientRequest, http::HeaderValue,
};
use uuid::Uuid;

#[derive(Clone)]
struct MockGateway {
    state: Arc<Mutex<MockState>>,
    approval_decided: Arc<Notify>,
    cancelled_notify: Arc<Notify>,
}

struct MockState {
    provider_id: Id,
    model_id: String,
    catalog_source: String,
    threads: Vec<Thread>,
    events: Vec<Event>,
    last_event: u64,
    commands: Vec<Command>,
    decisions: Vec<(Id, Id, String, ApprovalDecision)>,
    cancel_count: usize,
    pending_cancel_turn: bool,
    run_cancelled: bool,
}

impl MockGateway {
    fn new() -> Self {
        let provider_id = Uuid::new_v4();
        let model_id = format!("model-{}", Uuid::new_v4().simple());
        let catalog_source = format!("https://api-{}.example/v1/models", Uuid::new_v4().simple());
        Self {
            state: Arc::new(Mutex::new(MockState {
                provider_id,
                model_id,
                catalog_source,
                threads: Vec::new(),
                events: Vec::new(),
                last_event: 0,
                commands: Vec::new(),
                decisions: Vec::new(),
                cancel_count: 0,
                pending_cancel_turn: false,
                run_cancelled: false,
            })),
            approval_decided: Arc::new(Notify::new()),
            cancelled_notify: Arc::new(Notify::new()),
        }
    }

    fn model_key(&self) -> ModelKey {
        let s = self.state.lock().unwrap();
        ModelKey {
            provider: s.provider_id,
            model: s.model_id.clone(),
        }
    }

    fn cancel_count(&self) -> usize {
        self.state.lock().unwrap().cancel_count
    }

    fn decisions(&self) -> Vec<(Id, Id, String, ApprovalDecision)> {
        self.state.lock().unwrap().decisions.clone()
    }

    fn record_change(&self, thread_id: Id, edit: impl FnOnce(&mut Thread)) {
        let mut s = self.state.lock().unwrap();
        if let Some(thread) = s.threads.iter_mut().find(|t| t.id == thread_id) {
            edit(thread);
            s.last_event += 1;
            let seq = s.last_event;
            s.events.push(Event {
                sequence: seq,
                at: seq,
                kind: EventKind::ThreadChanged { id: thread_id },
            });
        }
    }

    fn make_tool_call(
        id: &str,
        tool: &str,
        state: ToolCallState,
        output: Option<&str>,
    ) -> ToolCall {
        let state_str = serde_json::to_value(state).unwrap();
        serde_json::from_value(json!({
            "id": id,
            "tool": tool,
            "arguments": "{\"path\":\"README.md\"}",
            "digest": format!("sha256-{id}"),
            "state": state_str,
            "output": output,
        }))
        .unwrap()
    }

    fn snapshot(&self) -> Snapshot {
        let s = self.state.lock().unwrap();
        let catalog = Catalog {
            provider: s.provider_id,
            source: s.catalog_source.clone(),
            fetched_at: 1_700_000_000,
            expires_at: 1_700_003_600,
            models: vec![ModelInfo {
                key: ModelKey {
                    provider: s.provider_id,
                    model: s.model_id.clone(),
                },
                name: format!("Runtime Model {}", s.model_id),
                context_limit: Some(65_536),
                output_limit: None,
                input_cost_per_token: None,
                output_cost_per_token: None,
                reasoning: Some(true),
                reasoning_efforts: vec!["low".to_owned(), "high".to_owned()],
                reasoning_object: false,
                image_input: Some(false),
            }],
            balance: None,
            balance_currency: None,
            token_balance: None,
        };
        Snapshot {
            settings: Settings::default(),
            threads: s.threads.clone(),
            projects: Vec::new(),
            catalogs: vec![catalog],
            downloads: Vec::new(),
            plugins: Vec::new(),
            last_event: s.last_event,
            managed_joshua_provider: None,
            joshua_instances: Vec::new(),
            messengers: Vec::new(),
            mcp_servers: Vec::new(),
            jobs: Vec::new(),
            extension_proposals: Vec::new(),
            goals: Vec::new(),
            work_items: Vec::new(),
            staffing: Vec::new(),
        }
    }

    async fn run_scripted_turn(&self, thread_id: Id, text: String) -> Reply {
        let cancel_mode = text.contains("WAIT_FOR_CANCEL");
        let user_msg = Message::new(Role::User, text, 1, CodingBackend::Native);
        {
            let mut s = self.state.lock().unwrap();
            s.pending_cancel_turn = cancel_mode;
            s.run_cancelled = false;
        }
        self.record_change(thread_id, |t| {
            t.messages.push(user_msg);
            t.state = RunState::Running;
        });

        if cancel_mode {
            loop {
                if self.state.lock().unwrap().run_cancelled {
                    break;
                }
                tokio::select! {
                    () = self.cancelled_notify.notified() => {}
                    () = tokio::time::sleep(Duration::from_millis(10)) => {}
                }
            }
            self.record_change(thread_id, |t| {
                t.state = RunState::Cancelled;
            });
            let thread = self
                .state
                .lock()
                .unwrap()
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .cloned()
                .unwrap();
            return Reply::Thread(Box::new(thread));
        }

        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut assistant = Message::new(Role::Assistant, String::new(), 2, CodingBackend::Native);
        assistant.reasoning = "Analyzing request".to_owned();
        assistant.text = "Hel".to_owned();
        let assistant_id = assistant.id;
        self.record_change(thread_id, |t| {
            t.messages.push(assistant);
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        let approval_id = Uuid::new_v4();
        let call_id = format!("call-{}", Uuid::new_v4().simple());
        let digest = format!("sha256-{call_id}");
        self.record_change(thread_id, |t| {
            if let Some(msg) = t.messages.iter_mut().find(|m| m.id == assistant_id) {
                msg.text = "Hello".to_owned();
                msg.tool_calls = vec![Self::make_tool_call(
                    &call_id,
                    "write_file",
                    ToolCallState::AwaitingApproval,
                    None,
                )];
            }
            t.approvals.push(ApprovalRequest {
                id: approval_id,
                message: assistant_id,
                call: call_id.clone(),
                tool: "write_file".to_owned(),
                arguments: "{\"path\":\"README.md\"}".to_owned(),
                digest: digest.clone(),
                capabilities: BTreeSet::new(),
                requested_at: 42,
            });
        });

        self.approval_decided.notified().await;
        let approved = self
            .state
            .lock()
            .unwrap()
            .decisions
            .iter()
            .rev()
            .find(|(_, id, _, _)| *id == approval_id)
            .is_some_and(|(_, _, _, decision)| *decision == ApprovalDecision::Approve);

        self.record_change(thread_id, |t| {
            t.approvals.clear();
            if let Some(msg) = t.messages.iter_mut().find(|m| m.id == assistant_id) {
                msg.tool_calls = vec![if approved {
                    Self::make_tool_call(
                        &call_id,
                        "write_file",
                        ToolCallState::Succeeded,
                        Some("wrote README.md"),
                    )
                } else {
                    Self::make_tool_call(
                        &call_id,
                        "write_file",
                        ToolCallState::Denied,
                        Some("denied"),
                    )
                }];
                msg.text = "Hello world".to_owned();
            }
            t.state = RunState::Complete;
        });

        let thread = self
            .state
            .lock()
            .unwrap()
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .cloned()
            .unwrap();
        Reply::Thread(Box::new(thread))
    }
}

impl HarnessBackend for MockGateway {
    async fn call(&self, command: Command) -> Result<Reply, BackendError> {
        {
            self.state.lock().unwrap().commands.push(command.clone());
        }
        match command {
            Command::Snapshot => Ok(Reply::Snapshot(Box::new(self.snapshot()))),
            Command::CreateThread { title, mode } => {
                let thread = Thread::new(title, mode);
                let mut s = self.state.lock().unwrap();
                s.threads.push(thread.clone());
                s.last_event += 1;
                let seq = s.last_event;
                s.events.push(Event {
                    sequence: seq,
                    at: seq,
                    kind: EventKind::ThreadChanged { id: thread.id },
                });
                Ok(Reply::Thread(Box::new(thread)))
            }
            Command::ConfigureThread {
                id,
                mode,
                model,
                subagent_models,
            } => {
                let mut s = self.state.lock().unwrap();
                let Some(thread) = s.threads.iter_mut().find(|t| t.id == id) else {
                    return Ok(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "thread not found",
                    )));
                };
                thread.mode = mode;
                thread.model = model;
                thread.subagent_models = subagent_models;
                Ok(Reply::Thread(Box::new(thread.clone())))
            }
            Command::Events { after } => {
                let s = self.state.lock().unwrap();
                let events = s
                    .events
                    .iter()
                    .filter(|e| e.sequence > after)
                    .cloned()
                    .collect();
                Ok(Reply::Events(events))
            }
            Command::Send { thread, text, .. } => Ok(self.run_scripted_turn(thread, text).await),
            Command::CancelRun { .. } | Command::CancelRunOf { .. } => {
                {
                    let mut s = self.state.lock().unwrap();
                    s.cancel_count += 1;
                    s.run_cancelled = true;
                }
                self.cancelled_notify.notify_waiters();
                Ok(Reply::Ok)
            }
            Command::ResolveApproval {
                thread,
                approval,
                digest,
                decision,
            } => {
                let mut s = self.state.lock().unwrap();
                let Some(existing) = s.threads.iter().find(|t| t.id == thread) else {
                    return Ok(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "thread not found",
                    )));
                };
                let Some(pending) = existing.approvals.iter().find(|a| a.id == approval) else {
                    return Ok(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "approval already resolved or unknown",
                    )));
                };
                if pending.digest != digest {
                    return Ok(Reply::Error(ErrorReport::new(
                        ErrorKind::Conflict,
                        "approval digest mismatch",
                    )));
                }
                s.decisions.push((thread, approval, digest, decision));
                drop(s);
                self.approval_decided.notify_waiters();
                Ok(Reply::Ok)
            }
            _ => Ok(Reply::Ok),
        }
    }
}

fn fast_config() -> BridgeConfig {
    BridgeConfig {
        poll_interval: Duration::from_millis(10),
        max_frame_bytes: a206_localharness::MAX_FRAME_BYTES,
    }
}

#[tokio::test]
async fn int_019_non_loopback_bind_refused_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let backend = MockGateway::new();
    for addr in [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 10, 2)), 9410),
    ] {
        let err = match BoundWsServer::bind(dir.path(), addr, backend.clone(), fast_config()).await
        {
            Ok(_) => panic!("expected NonLoopbackBind for {addr}"),
            Err(err) => err,
        };
        assert!(matches!(err, LocalHarnessError::NonLoopbackBind(a) if a == addr));
    }
}

#[tokio::test]
async fn int_019_sealed_environment_refused_per_env_007() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(a206_broker::ENVIRONMENT_MARKER), b"").unwrap();
    let backend = MockGateway::new();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    let ws_err =
        match BoundWsServer::bind(dir.path(), loopback, backend.clone(), fast_config()).await {
            Ok(_) => panic!("expected SealedEnvironment for WS"),
            Err(err) => err,
        };
    assert!(matches!(ws_err, LocalHarnessError::SealedEnvironment));

    let stdio_err = serve_stdio(dir.path(), backend, fast_config())
        .await
        .unwrap_err();
    assert!(matches!(stdio_err, LocalHarnessError::SealedEnvironment));
}

#[tokio::test]
async fn int_019_ws_missing_and_wrong_token_refused() {
    let dir = tempfile::tempdir().unwrap();
    let backend = MockGateway::new();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = BoundWsServer::bind(dir.path(), loopback, backend, fast_config())
        .await
        .unwrap();
    let handshake = server.handshake();

    assert!(handshake.ready);
    assert_eq!(handshake.protocol_version, PROTOCOL_VERSION);
    assert!(handshake.url.starts_with("ws://127.0.0.1:"));
    assert!(
        !handshake.url.contains(&handshake.token),
        "token must never appear in the WebSocket URL"
    );
    let debug = format!("{handshake:?}");
    assert!(!debug.contains(&handshake.token), "token leaked in Debug");

    let stop = Arc::new(Notify::new());
    let stop_rx = stop.clone();
    let handle = tokio::spawn(async move {
        server.serve_until(stop_rx.notified()).await.unwrap();
    });

    // Missing auth header -> 401 Unauthorized.
    let err = tokio_tungstenite::connect_async(&handshake.url)
        .await
        .unwrap_err();
    match err {
        tungstenite::Error::Http(resp) => assert_eq!(resp.status(), 401),
        other => panic!("expected HTTP 401 for missing token, got {other:?}"),
    }

    // Wrong Bearer token -> 401 Unauthorized.
    let mut bad_bearer = handshake.url.clone().into_client_request().unwrap();
    bad_bearer.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", Uuid::new_v4().simple())).unwrap(),
    );
    let err = tokio_tungstenite::connect_async(bad_bearer)
        .await
        .unwrap_err();
    match err {
        tungstenite::Error::Http(resp) => assert_eq!(resp.status(), 401),
        other => panic!("expected HTTP 401 for wrong bearer token, got {other:?}"),
    }

    // Wrong custom token header -> 401 Unauthorized.
    let mut bad_custom = handshake.url.clone().into_client_request().unwrap();
    bad_custom.headers_mut().insert(
        TOKEN_HEADER,
        HeaderValue::from_str(&Uuid::new_v4().simple().to_string()).unwrap(),
    );
    let err = tokio_tungstenite::connect_async(bad_custom)
        .await
        .unwrap_err();
    match err {
        tungstenite::Error::Http(resp) => assert_eq!(resp.status(), 401),
        other => panic!("expected HTTP 401 for wrong custom header token, got {other:?}"),
    }

    stop.notify_waiters();
    handle.await.unwrap();
}

async fn send_stdio_req<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    framing: StdioFraming,
    req: &WireRequest,
) {
    let bytes = serde_json::to_vec(req).unwrap();
    write_frame(writer, framing, &bytes, a206_localharness::MAX_FRAME_BYTES)
        .await
        .unwrap();
}

async fn recv_stdio_msg<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    framing: &mut StdioFraming,
) -> WireServerMessage {
    let payload = read_frame(reader, framing, a206_localharness::MAX_FRAME_BYTES)
        .await
        .unwrap()
        .expect("expected server message");
    serde_json::from_slice(&payload).unwrap()
}

#[tokio::test]
async fn int_019_full_lifecycle_over_stdio_length_prefixed() {
    let backend = MockGateway::new();
    let expected_model = backend.model_key();
    let (client_to_server, server_reader) = tokio::io::duplex(64 * 1024);
    let (server_writer, server_to_client) = tokio::io::duplex(64 * 1024);

    let server_backend = backend.clone();
    let server_task = tokio::spawn(async move {
        serve_io(
            server_backend,
            server_reader,
            server_writer,
            fast_config(),
            StdioFraming::Auto,
        )
        .await
    });

    let mut tx = client_to_server;
    let mut rx = BufReader::new(server_to_client);
    let mut rx_framing = StdioFraming::LengthPrefixedLe;
    let tx_framing = StdioFraming::LengthPrefixedLe;

    // Pre-initialize requests must be rejected.
    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "pre-init".to_owned(),
            request: HarnessRequest::ListSessions(ListSessionsRequest {}),
        },
    )
    .await;
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => {
            assert_eq!(resp.id, "pre-init");
            assert_eq!(resp.error.unwrap().code, "not_initialized");
        }
        other => panic!("expected not_initialized response, got {other:?}"),
    }

    // Wrong protocol version is refused cleanly.
    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "bad-ver".to_owned(),
            request: HarnessRequest::Initialize(InitializeRequest {
                protocol_version: 999,
                client_name: Some("test-sdk".to_owned()),
                client_version: None,
            }),
        },
    )
    .await;
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => {
            assert_eq!(resp.error.unwrap().code, "unsupported_protocol_version");
        }
        other => panic!("expected unsupported_protocol_version, got {other:?}"),
    }

    // 1. Initialize -> returns capabilities and live runtime-generated catalog models.
    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "init-1".to_owned(),
            request: HarnessRequest::Initialize(InitializeRequest {
                protocol_version: PROTOCOL_VERSION,
                client_name: Some("test-sdk".to_owned()),
                client_version: Some("0.1.0".to_owned()),
            }),
        },
    )
    .await;
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => {
            let Some(HarnessResult::Initialize(init)) = resp.result else {
                panic!("expected Initialize result, got {resp:?}");
            };
            assert_eq!(init.protocol_version, PROTOCOL_VERSION);
            assert!(init.capabilities.streaming && init.capabilities.approvals);
            assert_eq!(init.models.len(), 1);
            assert_eq!(init.models[0].provider_id, expected_model.provider);
            assert_eq!(init.models[0].model_id, expected_model.model);
            assert_eq!(init.models[0].output_limit, None);
        }
        other => panic!("expected Initialize response, got {other:?}"),
    }

    // 2. CreateSession -> GetSession -> ListSessions.
    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "create-1".to_owned(),
            request: HarnessRequest::CreateSession(CreateSessionRequest {
                title: "Stdio Lifecycle".to_owned(),
                mode: Some(Mode::Code),
                model: Some(expected_model.clone()),
            }),
        },
    )
    .await;
    let session_id = match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => match resp.result {
            Some(HarnessResult::CreateSession(summary)) => {
                assert_eq!(summary.title, "Stdio Lifecycle");
                assert_eq!(summary.mode, Mode::Code);
                assert_eq!(summary.model, Some(expected_model));
                summary.session_id
            }
            other => panic!("expected CreateSession result, got {other:?}"),
        },
        other => panic!("expected CreateSession response, got {other:?}"),
    };

    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "get-1".to_owned(),
            request: HarnessRequest::GetSession(GetSessionRequest { session_id }),
        },
    )
    .await;
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => match resp.result {
            Some(HarnessResult::GetSession(detail)) => {
                assert_eq!(detail.session_id, session_id);
                assert_eq!(detail.title, "Stdio Lifecycle");
            }
            other => panic!("expected GetSession result, got {other:?}"),
        },
        other => panic!("expected GetSession response, got {other:?}"),
    }

    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "list-1".to_owned(),
            request: HarnessRequest::ListSessions(ListSessionsRequest {}),
        },
    )
    .await;
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => match resp.result {
            Some(HarnessResult::ListSessions { sessions }) => {
                assert_eq!(sessions.len(), 1);
                assert_eq!(sessions[0].session_id, session_id);
            }
            other => panic!("expected ListSessions result, got {other:?}"),
        },
        other => panic!("expected ListSessions response, got {other:?}"),
    }

    // 3. SendTurn -> streaming ReasoningDelta, TextDelta, ToolCall, ApprovalRequired -> ResolveApproval -> ToolResult -> TurnComplete.
    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "turn-1".to_owned(),
            request: HarnessRequest::SendTurn(SendTurnRequest {
                session_id,
                text: "Edit README".to_owned(),
                attachments: Vec::new(),
            }),
        },
    )
    .await;
    let turn_id = match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => match resp.result {
            Some(HarnessResult::SendTurn(accepted)) => {
                assert_eq!(accepted.session_id, session_id);
                accepted.turn_id
            }
            other => panic!("expected SendTurn result, got {other:?}"),
        },
        other => panic!("expected SendTurn response, got {other:?}"),
    };

    let mut reasoning = String::new();
    let mut text = String::new();
    let mut saw_tool_call = false;
    let mut saw_tool_result = false;
    let mut completed = false;

    while !completed {
        match recv_stdio_msg(&mut rx, &mut rx_framing).await {
            WireServerMessage::Event(ev) => {
                assert_eq!(ev.session_id, session_id);
                assert_eq!(ev.turn_id, turn_id);
                match ev.payload {
                    TurnEvent::ReasoningDelta { delta, .. } => reasoning.push_str(&delta),
                    TurnEvent::TextDelta { delta, .. } => text.push_str(&delta),
                    TurnEvent::ToolCall { tool, .. } => {
                        assert_eq!(tool, "write_file");
                        saw_tool_call = true;
                    }
                    TurnEvent::ApprovalRequired {
                        approval_id,
                        digest,
                        tool,
                        ..
                    } => {
                        assert_eq!(tool, "write_file");
                        // First verify a mismatched digest is rejected by the gateway.
                        send_stdio_req(
                            &mut tx,
                            tx_framing,
                            &WireRequest {
                                id: "approve-bad".to_owned(),
                                request: HarnessRequest::ResolveApproval(ResolveApprovalRequest {
                                    session_id,
                                    approval_id,
                                    digest: "wrong-digest".to_owned(),
                                    decision: ApprovalDecision::Approve,
                                }),
                            },
                        )
                        .await;
                        // Then send the exact gateway digest to approve.
                        send_stdio_req(
                            &mut tx,
                            tx_framing,
                            &WireRequest {
                                id: "approve-ok".to_owned(),
                                request: HarnessRequest::ResolveApproval(ResolveApprovalRequest {
                                    session_id,
                                    approval_id,
                                    digest,
                                    decision: ApprovalDecision::Approve,
                                }),
                            },
                        )
                        .await;
                    }
                    TurnEvent::ToolResult { state, output, .. } => {
                        assert_eq!(state, ToolCallState::Succeeded);
                        assert_eq!(output.as_deref(), Some("wrote README.md"));
                        saw_tool_result = true;
                    }
                    TurnEvent::TurnComplete { state, error } => {
                        assert_eq!(state, RunState::Complete);
                        assert!(error.is_none());
                        completed = true;
                    }
                    TurnEvent::Error { error } => panic!("unexpected turn error: {error:?}"),
                }
            }
            WireServerMessage::Response(resp) => match resp.id.as_str() {
                "approve-bad" => assert_eq!(resp.error.unwrap().code, "conflict"),
                "approve-ok" => assert!(resp.error.is_none()),
                other => panic!("unexpected response id {other}"),
            },
        }
    }

    assert_eq!(reasoning, "Analyzing request");
    assert_eq!(text, "Hello world");
    assert!(saw_tool_call);
    assert!(saw_tool_result);
    assert_eq!(backend.decisions().len(), 1);

    // 4. CancelTurn -> gateway receives cancel and TurnComplete reports Cancelled.
    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "turn-cancel".to_owned(),
            request: HarnessRequest::SendTurn(SendTurnRequest {
                session_id,
                text: "WAIT_FOR_CANCEL".to_owned(),
                attachments: Vec::new(),
            }),
        },
    )
    .await;
    let cancel_turn_id = match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => match resp.result {
            Some(HarnessResult::SendTurn(accepted)) => accepted.turn_id,
            other => panic!("expected SendTurn accepted, got {other:?}"),
        },
        other => panic!("expected SendTurn response, got {other:?}"),
    };

    tokio::time::sleep(Duration::from_millis(25)).await;
    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "cancel-1".to_owned(),
            request: HarnessRequest::CancelTurn(CancelTurnRequest {
                session_id,
                turn_id: Some(cancel_turn_id),
            }),
        },
    )
    .await;

    let mut saw_cancel_resp = false;
    let mut saw_cancelled_complete = false;
    while !(saw_cancel_resp && saw_cancelled_complete) {
        match recv_stdio_msg(&mut rx, &mut rx_framing).await {
            WireServerMessage::Response(resp) if resp.id == "cancel-1" => {
                assert!(matches!(
                    resp.result,
                    Some(HarnessResult::CancelTurn(r)) if r.cancelled
                ));
                saw_cancel_resp = true;
            }
            WireServerMessage::Event(ev) => {
                if let TurnEvent::TurnComplete { state, .. } = ev.payload {
                    assert_eq!(state, RunState::Cancelled);
                    saw_cancelled_complete = true;
                }
            }
            other => panic!("unexpected message during cancel: {other:?}"),
        }
    }
    assert!(backend.cancel_count() >= 1);

    // 5. Shutdown -> clean exit.
    send_stdio_req(
        &mut tx,
        tx_framing,
        &WireRequest {
            id: "shutdown-1".to_owned(),
            request: HarnessRequest::Shutdown(ShutdownRequest {}),
        },
    )
    .await;
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => {
            assert!(matches!(
                resp.result,
                Some(HarnessResult::Shutdown { ok: true })
            ));
        }
        other => panic!("expected Shutdown response, got {other:?}"),
    }

    server_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn int_019_full_lifecycle_over_loopback_ws() {
    let dir = tempfile::tempdir().unwrap();
    let backend = MockGateway::new();
    let expected_model = backend.model_key();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = BoundWsServer::bind(dir.path(), loopback, backend.clone(), fast_config())
        .await
        .unwrap();
    let handshake = server.handshake();

    let server_task = tokio::spawn(async move { server.serve().await });

    let mut req = handshake.url.clone().into_client_request().unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", handshake.token)).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    async fn ws_send<S>(ws: &mut S, req: &WireRequest)
    where
        S: futures_util::Sink<WsMessage, Error = tungstenite::Error> + Unpin,
    {
        let text = serde_json::to_string(req).unwrap();
        ws.send(WsMessage::Text(text.into())).await.unwrap();
    }

    async fn ws_recv<S>(ws: &mut S) -> WireServerMessage
    where
        S: futures_util::Stream<Item = Result<WsMessage, tungstenite::Error>> + Unpin,
    {
        while let Some(frame) = ws.next().await {
            if let WsMessage::Text(text) = frame.unwrap() {
                return serde_json::from_str(&text).unwrap();
            }
        }
        panic!("WebSocket closed before expected message");
    }

    // 1. Initialize
    ws_send(
        &mut ws,
        &WireRequest {
            id: "ws-init".to_owned(),
            request: HarnessRequest::Initialize(InitializeRequest {
                protocol_version: PROTOCOL_VERSION,
                client_name: Some("ws-client".to_owned()),
                client_version: Some("1.0".to_owned()),
            }),
        },
    )
    .await;
    match ws_recv(&mut ws).await {
        WireServerMessage::Response(resp) => {
            let Some(HarnessResult::Initialize(init)) = resp.result else {
                panic!("expected Initialize result, got {resp:?}");
            };
            assert_eq!(init.models.len(), 1);
            assert_eq!(init.models[0].model_id, expected_model.model);
        }
        other => panic!("expected Initialize response, got {other:?}"),
    }

    // 2. CreateSession
    ws_send(
        &mut ws,
        &WireRequest {
            id: "ws-create".to_owned(),
            request: HarnessRequest::CreateSession(CreateSessionRequest {
                title: "WS Lifecycle".to_owned(),
                mode: Some(Mode::Code),
                model: None,
            }),
        },
    )
    .await;
    let session_id = match ws_recv(&mut ws).await {
        WireServerMessage::Response(resp) => match resp.result {
            Some(HarnessResult::CreateSession(summary)) => summary.session_id,
            other => panic!("expected CreateSession result, got {other:?}"),
        },
        other => panic!("expected CreateSession response, got {other:?}"),
    };

    // 3. SendTurn + ApprovalRequired + ResolveApproval + TurnComplete
    ws_send(
        &mut ws,
        &WireRequest {
            id: "ws-turn".to_owned(),
            request: HarnessRequest::SendTurn(SendTurnRequest {
                session_id,
                text: "Run tool".to_owned(),
                attachments: Vec::new(),
            }),
        },
    )
    .await;
    assert!(matches!(
        ws_recv(&mut ws).await,
        WireServerMessage::Response(r) if matches!(r.result, Some(HarnessResult::SendTurn(_)))
    ));

    let mut deltas = String::new();
    let mut saw_denied_result = false;
    let mut done = false;
    while !done {
        match ws_recv(&mut ws).await {
            WireServerMessage::Event(ev) => match ev.payload {
                TurnEvent::TextDelta { delta, .. } => deltas.push_str(&delta),
                TurnEvent::ApprovalRequired {
                    approval_id,
                    digest,
                    ..
                } => {
                    ws_send(
                        &mut ws,
                        &WireRequest {
                            id: "ws-deny".to_owned(),
                            request: HarnessRequest::ResolveApproval(ResolveApprovalRequest {
                                session_id,
                                approval_id,
                                digest,
                                decision: ApprovalDecision::Deny,
                            }),
                        },
                    )
                    .await;
                }
                TurnEvent::ToolResult { state, .. } => {
                    assert_eq!(state, ToolCallState::Denied);
                    saw_denied_result = true;
                }
                TurnEvent::TurnComplete { state, .. } => {
                    assert_eq!(state, RunState::Complete);
                    done = true;
                }
                TurnEvent::ReasoningDelta { .. } | TurnEvent::ToolCall { .. } => {}
                TurnEvent::Error { error } => panic!("unexpected turn error: {error:?}"),
            },
            WireServerMessage::Response(resp) => {
                assert_eq!(resp.id, "ws-deny");
                assert!(resp.error.is_none());
            }
        }
    }
    assert_eq!(deltas, "Hello world");
    assert!(saw_denied_result);

    // 4. CancelTurn
    ws_send(
        &mut ws,
        &WireRequest {
            id: "ws-turn-cancel".to_owned(),
            request: HarnessRequest::SendTurn(SendTurnRequest {
                session_id,
                text: "WAIT_FOR_CANCEL".to_owned(),
                attachments: Vec::new(),
            }),
        },
    )
    .await;
    assert!(matches!(
        ws_recv(&mut ws).await,
        WireServerMessage::Response(r) if matches!(r.result, Some(HarnessResult::SendTurn(_)))
    ));
    tokio::time::sleep(Duration::from_millis(25)).await;
    ws_send(
        &mut ws,
        &WireRequest {
            id: "ws-cancel".to_owned(),
            request: HarnessRequest::CancelTurn(CancelTurnRequest {
                session_id,
                turn_id: None,
            }),
        },
    )
    .await;

    let mut saw_cancel_resp = false;
    let mut saw_cancelled_ev = false;
    while !(saw_cancel_resp && saw_cancelled_ev) {
        match ws_recv(&mut ws).await {
            WireServerMessage::Response(r) if r.id == "ws-cancel" => saw_cancel_resp = true,
            WireServerMessage::Event(ev)
                if matches!(
                    ev.payload,
                    TurnEvent::TurnComplete {
                        state: RunState::Cancelled,
                        ..
                    }
                ) =>
            {
                saw_cancelled_ev = true;
            }
            _ => {}
        }
    }

    // 5. Shutdown stops server cleanly.
    ws_send(
        &mut ws,
        &WireRequest {
            id: "ws-shutdown".to_owned(),
            request: HarnessRequest::Shutdown(ShutdownRequest {}),
        },
    )
    .await;
    assert!(matches!(
        ws_recv(&mut ws).await,
        WireServerMessage::Response(r)
            if matches!(r.result, Some(HarnessResult::Shutdown { ok: true }))
    ));

    server_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn int_019_stdio_rejects_malformed_and_oversized_frames() {
    let backend = MockGateway::new();
    let small_config = BridgeConfig {
        poll_interval: Duration::from_millis(10),
        max_frame_bytes: 512,
    };

    // 1. NDJSON malformed JSON + unknown method -> structured responses, then oversized line -> FrameTooLarge.
    let (mut client_tx, server_rx) = tokio::io::duplex(8 * 1024);
    let (server_tx, client_rx) = tokio::io::duplex(8 * 1024);
    let server_task = tokio::spawn(serve_io(
        backend.clone(),
        server_rx,
        server_tx,
        small_config,
        StdioFraming::Auto,
    ));

    let mut rx = BufReader::new(client_rx);
    let mut rx_framing = StdioFraming::NewlineDelimited;

    client_tx.write_all(b"{not valid json}\n").await.unwrap();
    client_tx.flush().await.unwrap();
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => {
            assert_eq!(resp.error.unwrap().code, "malformed_frame");
        }
        other => panic!("expected malformed_frame, got {other:?}"),
    }

    client_tx
        .write_all(b"{\"id\":\"u1\",\"method\":\"bogus_op\",\"params\":{}}\n")
        .await
        .unwrap();
    client_tx.flush().await.unwrap();
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => {
            assert_eq!(resp.id, "u1");
            assert_eq!(resp.error.unwrap().code, "unknown_method");
        }
        other => panic!("expected unknown_method, got {other:?}"),
    }

    // Oversized NDJSON line (> 512 bytes) is rejected without allocating unbounded memory.
    let oversized_line = format!("{{\"id\":\"big\",\"pad\":\"{}\"}}\n", "a".repeat(600));
    client_tx
        .write_all(oversized_line.as_bytes())
        .await
        .unwrap();
    client_tx.flush().await.unwrap();
    let err = server_task.await.unwrap().unwrap_err();
    assert!(matches!(
        err,
        LocalHarnessError::FrameTooLarge { max: 512, .. }
    ));

    // 2. Oversized 4-byte LE length prefix (> 512 bytes) is rejected immediately before reading body.
    let (mut le_tx, le_server_rx) = tokio::io::duplex(1024);
    let (le_server_tx, _le_client_rx) = tokio::io::duplex(1024);
    let le_task = tokio::spawn(serve_io(
        backend,
        le_server_rx,
        le_server_tx,
        small_config,
        StdioFraming::Auto,
    ));
    let huge_len: u32 = 10_000_000;
    le_tx.write_all(&huge_len.to_le_bytes()).await.unwrap();
    le_tx.flush().await.unwrap();
    let err = le_task.await.unwrap().unwrap_err();
    assert!(matches!(
        err,
        LocalHarnessError::FrameTooLarge {
            size: 10_000_000,
            max: 512
        }
    ));
}

#[tokio::test]
async fn int_019_ws_rejects_malformed_binary_and_oversized_frames() {
    let dir = tempfile::tempdir().unwrap();
    let backend = MockGateway::new();
    let small_config = BridgeConfig {
        poll_interval: Duration::from_millis(10),
        max_frame_bytes: 512,
    };
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = BoundWsServer::bind(dir.path(), loopback, backend, small_config)
        .await
        .unwrap();
    let handshake = server.handshake();

    let stop = Arc::new(Notify::new());
    let stop_rx = stop.clone();
    let server_task = tokio::spawn(async move {
        server.serve_until(stop_rx.notified()).await.unwrap();
    });

    let mut req = handshake.url.clone().into_client_request().unwrap();
    req.headers_mut().insert(
        TOKEN_HEADER,
        HeaderValue::from_str(&handshake.token).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    // Malformed JSON -> structured error response.
    ws.send(WsMessage::Text("{broken".into())).await.unwrap();
    let reply: WireServerMessage = match ws.next().await.unwrap().unwrap() {
        WsMessage::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected text response, got {other:?}"),
    };
    assert!(matches!(
        reply,
        WireServerMessage::Response(r) if r.error.as_ref().is_some_and(|e| e.code == "malformed_frame")
    ));

    // Binary frame -> structured invalid_request error.
    ws.send(WsMessage::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();
    let reply: WireServerMessage = match ws.next().await.unwrap().unwrap() {
        WsMessage::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected text response, got {other:?}"),
    };
    assert!(matches!(
        reply,
        WireServerMessage::Response(r) if r.error.as_ref().is_some_and(|e| e.code == "invalid_request")
    ));

    // Oversized text frame (> 512 bytes) -> server rejects with frame_too_large and closes.
    let huge_text = format!("{{\"id\":\"big\",\"pad\":\"{}\"}}", "x".repeat(700));
    ws.send(WsMessage::Text(huge_text.into())).await.unwrap();
    let mut saw_rejection = false;
    while let Some(item) = ws.next().await {
        match item {
            Ok(WsMessage::Text(t)) => {
                let msg: WireServerMessage = serde_json::from_str(&t).unwrap();
                if matches!(
                    msg,
                    WireServerMessage::Response(r)
                        if r.error.as_ref().is_some_and(|e| e.code == "frame_too_large")
                ) {
                    saw_rejection = true;
                }
            }
            Ok(WsMessage::Close(_)) | Err(_) => {
                saw_rejection = true;
                break;
            }
            _ => {}
        }
    }
    assert!(saw_rejection);

    stop.notify_waiters();
    server_task.await.unwrap();
}

#[tokio::test]
async fn int_019_disconnect_cancels_active_turn() {
    let backend = MockGateway::new();
    let (mut client_tx, server_rx) = tokio::io::duplex(32 * 1024);
    let (server_tx, client_rx) = tokio::io::duplex(32 * 1024);

    let server_task = tokio::spawn(serve_io(
        backend.clone(),
        server_rx,
        server_tx,
        fast_config(),
        StdioFraming::Auto,
    ));

    let mut rx = BufReader::new(client_rx);
    let mut rx_framing = StdioFraming::LengthPrefixedLe;
    let tx_framing = StdioFraming::LengthPrefixedLe;

    send_stdio_req(
        &mut client_tx,
        tx_framing,
        &WireRequest {
            id: "i1".to_owned(),
            request: HarnessRequest::Initialize(InitializeRequest {
                protocol_version: PROTOCOL_VERSION,
                client_name: None,
                client_version: None,
            }),
        },
    )
    .await;
    let _ = recv_stdio_msg(&mut rx, &mut rx_framing).await;

    send_stdio_req(
        &mut client_tx,
        tx_framing,
        &WireRequest {
            id: "c1".to_owned(),
            request: HarnessRequest::CreateSession(CreateSessionRequest {
                title: "Disconnect Test".to_owned(),
                mode: Some(Mode::Chat),
                model: None,
            }),
        },
    )
    .await;
    let session_id = match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => match resp.result {
            Some(HarnessResult::CreateSession(s)) => s.session_id,
            other => panic!("expected CreateSession, got {other:?}"),
        },
        other => panic!("expected response, got {other:?}"),
    };

    send_stdio_req(
        &mut client_tx,
        tx_framing,
        &WireRequest {
            id: "t1".to_owned(),
            request: HarnessRequest::SendTurn(SendTurnRequest {
                session_id,
                text: "WAIT_FOR_CANCEL".to_owned(),
                attachments: Vec::new(),
            }),
        },
    )
    .await;
    let _ = recv_stdio_msg(&mut rx, &mut rx_framing).await;
    tokio::time::sleep(Duration::from_millis(25)).await;

    // Abruptly disconnect client streams without sending Shutdown.
    drop(client_tx);
    drop(rx);

    server_task.await.unwrap().unwrap();
    assert!(
        backend.cancel_count() >= 1,
        "disconnect must cancel active gateway turns"
    );
}
