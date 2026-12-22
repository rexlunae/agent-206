//! Deterministic integration tests for `a206-localharness` (`INT-019`, `ENV-007`).
#![forbid(unsafe_code)]

use a206_core::{
    ApprovalDecision, ApprovalRequest, Catalog, CodingBackend, Command, ErrorKind, ErrorReport,
    Event, EventKind, Id, Message, Mode, ModelInfo, ModelKey, PromptAnswer, Reply, Role, RunState,
    Settings, Snapshot, Thread, ToolCall, ToolCallState, UserPrompt,
};
use a206_localharness::bridge::{BackendError, BridgeConfig, HarnessBackend, SessionBridge};
use a206_localharness::proto::{
    AnswerPromptRequest, CancelTurnRequest, CreateSessionRequest, GetSessionRequest,
    HarnessRequest, HarnessResult, InitializeRequest, ListSessionsRequest, PromptReply,
    ResolveApprovalRequest, SendTurnRequest, ShutdownRequest, TurnEvent, WireRequest,
    WireServerMessage,
};
use a206_localharness::stdio::{StdioFraming, read_frame, serve_io, serve_stdio, write_frame};
use a206_localharness::ws::{BoundWsServer, TOKEN_HEADER, WsLimits};
use a206_localharness::{LocalHarnessError, PROTOCOL_VERSION};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::{Notify, Semaphore};
use tokio_tungstenite::tungstenite::{
    self, Message as WsMessage, client::IntoClientRequest, http::HeaderValue,
};
use uuid::Uuid;

#[derive(Clone)]
struct MockGateway {
    state: Arc<Mutex<MockState>>,
    approval_decided: Arc<Notify>,
    cancelled_notify: Arc<Notify>,
    prompt_answered: Arc<Notify>,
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
    cancelled_threads: BTreeSet<Id>,
    /// Refuse `ConfigureThread` like a gateway whose model listing expired.
    fail_configure: bool,
    /// Refuse `DeleteThread`.
    fail_delete: bool,
    answers: Vec<(Id, Id, PromptAnswer)>,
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
                cancelled_threads: BTreeSet::new(),
                fail_configure: false,
                fail_delete: false,
                answers: Vec::new(),
            })),
            approval_decided: Arc::new(Notify::new()),
            cancelled_notify: Arc::new(Notify::new()),
            prompt_answered: Arc::new(Notify::new()),
        }
    }

    fn thread(&self, id: Id) -> Thread {
        self.state
            .lock()
            .unwrap()
            .threads
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap()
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

    fn thread_ids(&self) -> Vec<Id> {
        self.state
            .lock()
            .unwrap()
            .threads
            .iter()
            .map(|t| t.id)
            .collect()
    }

    fn count_commands(&self, matching: impl Fn(&Command) -> bool) -> usize {
        self.state
            .lock()
            .unwrap()
            .commands
            .iter()
            .filter(|c| matching(c))
            .count()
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
        let ask_user = text.contains("ASK_USER");
        let user_msg = Message::new(Role::User, text, 1, CodingBackend::Native);
        {
            let mut s = self.state.lock().unwrap();
            s.pending_cancel_turn = cancel_mode;
            s.cancelled_threads.remove(&thread_id);
        }
        self.record_change(thread_id, |t| {
            t.messages.push(user_msg);
            t.state = RunState::Running;
        });

        if ask_user {
            let prompt = UserPrompt {
                id: Uuid::new_v4(),
                call: format!("call-{}", Uuid::new_v4().simple()),
                question: format!("question-{}", Uuid::new_v4().simple()),
                choices: vec![format!("choice-{}", Uuid::new_v4().simple())],
                other: true,
                requested_at: 7,
            };
            self.record_change(thread_id, |t| t.prompts.push(prompt));
            // `notify_one` stores a permit, so an answer sent before this await is kept.
            self.prompt_answered.notified().await;
            let answer = self
                .state
                .lock()
                .unwrap()
                .answers
                .last()
                .map(|(_, _, answer)| answer.clone());
            let reply = match answer {
                Some(PromptAnswer::Text { text }) => format!("answered:{text}"),
                Some(PromptAnswer::Choice { index }) => format!("chose:{index}"),
                Some(PromptAnswer::Decline) | None => "declined".to_owned(),
            };
            let mut assistant = Message::new(Role::Assistant, reply, 2, CodingBackend::Native);
            assistant.reasoning = String::new();
            self.record_change(thread_id, |t| {
                t.prompts.clear();
                t.messages.push(assistant);
                t.state = RunState::Complete;
            });
            return Reply::Thread(Box::new(self.thread(thread_id)));
        }

        if cancel_mode {
            loop {
                if self
                    .state
                    .lock()
                    .unwrap()
                    .cancelled_threads
                    .contains(&thread_id)
                {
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

        // One notification wakes every waiting turn; each waits for its own decision or cancel.
        let mut was_cancelled = false;
        loop {
            let (decided, cancelled) = {
                let s = self.state.lock().unwrap();
                (
                    s.decisions.iter().any(|(_, id, _, _)| *id == approval_id),
                    s.cancelled_threads.contains(&thread_id),
                )
            };
            if decided {
                break;
            }
            if cancelled {
                was_cancelled = true;
                break;
            }
            tokio::select! {
                () = self.approval_decided.notified() => {}
                () = self.cancelled_notify.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
        if was_cancelled {
            self.record_change(thread_id, |t| {
                t.approvals.clear();
                t.state = RunState::Cancelled;
            });
            return Reply::Thread(Box::new(self.thread(thread_id)));
        }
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
                if s.fail_configure {
                    return Ok(Reply::Error(ErrorReport::new(
                        ErrorKind::Conflict,
                        "model is unavailable or its API catalog has expired; refresh the provider",
                    )));
                }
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
            Command::DeleteThread { thread } => {
                let mut s = self.state.lock().unwrap();
                if s.fail_delete {
                    return Ok(Reply::Error(ErrorReport::new(
                        ErrorKind::Storage,
                        "conversation store is read-only",
                    )));
                }
                s.threads.retain(|t| t.id != thread);
                Ok(Reply::Ok)
            }
            Command::AnswerPrompt {
                thread,
                prompt,
                answer,
            } => {
                let mut s = self.state.lock().unwrap();
                let known = s
                    .threads
                    .iter()
                    .find(|t| t.id == thread)
                    .is_some_and(|t| t.prompts.iter().any(|p| p.id == prompt));
                if !known {
                    return Ok(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "question already answered or unknown",
                    )));
                }
                s.answers.push((thread, prompt, answer));
                drop(s);
                self.prompt_answered.notify_one();
                Ok(Reply::Ok)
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
            Command::CancelRun { thread } | Command::CancelRunOf { thread, .. } => {
                {
                    let mut s = self.state.lock().unwrap();
                    s.cancel_count += 1;
                    s.cancelled_threads.insert(thread);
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
        ..BridgeConfig::default()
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
                    TurnEvent::PromptRequired { .. } => panic!("unexpected prompt request"),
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
                TurnEvent::PromptRequired { .. } => panic!("unexpected prompt request"),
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
        ..BridgeConfig::default()
    };

    // 1. NDJSON malformed JSON + unknown method -> structured responses, then oversized line -> FrameTooLarge.
    let (mut client_tx, server_rx) = tokio::io::duplex(8 * 1024);
    let (server_tx, client_rx) = tokio::io::duplex(8 * 1024);
    let server_task = tokio::spawn(serve_io(
        backend.clone(),
        server_rx,
        server_tx,
        small_config.clone(),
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
        ..BridgeConfig::default()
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

// ---------------------------------------------------------------------------
// Bridge-level regressions driven directly through `SessionBridge`.
// ---------------------------------------------------------------------------

struct Harness<B: HarnessBackend> {
    bridge: SessionBridge<B>,
    events: tokio::sync::mpsc::Receiver<WireServerMessage>,
}

impl<B: HarnessBackend> Harness<B> {
    async fn initialized(backend: B, config: BridgeConfig) -> Self {
        let (event_tx, events) = tokio::sync::mpsc::channel(1024);
        let mut harness = Self {
            bridge: SessionBridge::new(backend, config, event_tx),
            events,
        };
        let result = harness
            .request(HarnessRequest::Initialize(InitializeRequest {
                protocol_version: PROTOCOL_VERSION,
                client_name: None,
                client_version: None,
            }))
            .await;
        assert!(matches!(result, Ok(HarnessResult::Initialize(_))));
        harness
    }

    async fn request(
        &mut self,
        request: HarnessRequest,
    ) -> Result<HarnessResult, a206_localharness::proto::StructuredError> {
        let response = self
            .bridge
            .handle_request(WireRequest {
                id: Uuid::new_v4().to_string(),
                request,
            })
            .await;
        match (response.result, response.error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(error),
            other => panic!("response must carry exactly one of result and error: {other:?}"),
        }
    }

    async fn create_session(&mut self) -> Id {
        let Ok(HarnessResult::CreateSession(summary)) = self
            .request(HarnessRequest::CreateSession(CreateSessionRequest {
                title: format!("session-{}", Uuid::new_v4().simple()),
                mode: Some(Mode::Chat),
                model: None,
            }))
            .await
        else {
            panic!("create_session failed");
        };
        summary.session_id
    }

    async fn send_turn(
        &mut self,
        session_id: Id,
        text: &str,
    ) -> Result<Id, a206_localharness::proto::StructuredError> {
        match self
            .request(HarnessRequest::SendTurn(SendTurnRequest {
                session_id,
                text: text.to_owned(),
                attachments: Vec::new(),
            }))
            .await?
        {
            HarnessResult::SendTurn(accepted) => Ok(accepted.turn_id),
            other => panic!("expected SendTurn result, got {other:?}"),
        }
    }

    /// Next streamed event of `session_id` matching `wanted`, within a bound.
    async fn next_event<T>(
        &mut self,
        session_id: Id,
        mut wanted: impl FnMut(&TurnEvent) -> Option<T>,
    ) -> T {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let message = self.events.recv().await.expect("event channel closed");
                if let WireServerMessage::Event(event) = message
                    && event.session_id == session_id
                    && let Some(found) = wanted(&event.payload)
                {
                    return found;
                }
            }
        })
        .await
        .expect("expected event did not arrive")
    }
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition did not become true");
}

/// A gateway connection that serves at most `slots` requests at once and does
/// not read another command until one finishes, like `serve_connection`.
#[derive(Clone)]
struct ConnectionLimited {
    inner: MockGateway,
    slots: Arc<Semaphore>,
}

impl HarnessBackend for ConnectionLimited {
    async fn call(&self, command: Command) -> Result<Reply, BackendError> {
        let _slot = self.slots.acquire().await.expect("slots never close");
        self.inner.call(command).await
    }
}

#[tokio::test]
async fn int_019_cancel_of_a_finished_turn_never_stops_a_newer_run() {
    let backend = MockGateway::new();
    let mut harness = Harness::initialized(backend.clone(), fast_config()).await;
    let session_id = harness.create_session().await;

    // Turn A runs to completion over the bridge.
    let finished_turn = harness.send_turn(session_id, "Run tool").await.unwrap();
    let (approval_id, digest) = harness
        .next_event(session_id, |event| match event {
            TurnEvent::ApprovalRequired {
                approval_id,
                digest,
                ..
            } => Some((*approval_id, digest.clone())),
            _ => None,
        })
        .await;
    harness
        .request(HarnessRequest::ResolveApproval(ResolveApprovalRequest {
            session_id,
            approval_id,
            digest,
            decision: ApprovalDecision::Approve,
        }))
        .await
        .unwrap();
    harness
        .next_event(session_id, |event| {
            matches!(event, TurnEvent::TurnComplete { .. }).then_some(())
        })
        .await;

    // Another client starts a newer run in the same conversation.
    let other_client = {
        let backend = backend.clone();
        tokio::spawn(async move {
            backend
                .call(Command::Send {
                    thread: session_id,
                    text: "WAIT_FOR_CANCEL".to_owned(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                })
                .await
        })
    };
    wait_until(|| backend.thread(session_id).state == RunState::Running).await;

    // Cancelling the finished turn by id is refused and touches nothing.
    let refused = harness
        .request(HarnessRequest::CancelTurn(CancelTurnRequest {
            session_id,
            turn_id: Some(finished_turn),
        }))
        .await
        .unwrap_err();
    assert_eq!(refused.code, "not_found");
    assert!(refused.message.contains(&finished_turn.to_string()));
    assert_eq!(backend.cancel_count(), 0, "the newer run must keep running");
    assert!(!other_client.is_finished());

    // Without a turn id the caller asks for whatever run the session has.
    let Ok(HarnessResult::CancelTurn(result)) = harness
        .request(HarnessRequest::CancelTurn(CancelTurnRequest {
            session_id,
            turn_id: None,
        }))
        .await
    else {
        panic!("a conversation-wide cancel must be accepted");
    };
    assert!(result.cancelled);
    assert_eq!(result.turn_id, None);
    other_client.await.unwrap().unwrap();
    assert_eq!(backend.cancel_count(), 1);
}

#[tokio::test]
async fn int_019_create_session_with_refused_model_leaves_no_conversation() {
    let backend = MockGateway::new();
    let mut harness = Harness::initialized(backend.clone(), fast_config()).await;
    let model = backend.model_key();

    // The gateway refuses the model (for example, its listing expired).
    backend.state.lock().unwrap().fail_configure = true;
    let refused = harness
        .request(HarnessRequest::CreateSession(CreateSessionRequest {
            title: "Refused".to_owned(),
            mode: Some(Mode::Chat),
            model: Some(model.clone()),
        }))
        .await
        .unwrap_err();
    assert_eq!(refused.code, "conflict");
    assert!(refused.message.contains("unavailable"), "{refused:?}");
    assert!(
        refused.causes.is_empty(),
        "the clean rollback adds no cause: {refused:?}"
    );
    assert!(
        backend.thread_ids().is_empty(),
        "a refused session must not remain in the conversation list"
    );
    assert_eq!(
        backend.count_commands(|c| matches!(c, Command::DeleteThread { .. })),
        1
    );

    // An accepted model keeps its conversation and is never rolled back.
    backend.state.lock().unwrap().fail_configure = false;
    let Ok(HarnessResult::CreateSession(summary)) = harness
        .request(HarnessRequest::CreateSession(CreateSessionRequest {
            title: "Accepted".to_owned(),
            mode: Some(Mode::Chat),
            model: Some(model.clone()),
        }))
        .await
    else {
        panic!("an accepted model must create the session");
    };
    assert_eq!(summary.model, Some(model));
    assert_eq!(backend.thread_ids(), vec![summary.session_id]);
    assert_eq!(
        backend.count_commands(|c| matches!(c, Command::DeleteThread { .. })),
        1,
        "no further rollback"
    );
}

#[tokio::test]
async fn int_019_failed_rollback_is_reported_with_the_original_error() {
    let backend = MockGateway::new();
    let mut harness = Harness::initialized(backend.clone(), fast_config()).await;
    {
        let mut state = backend.state.lock().unwrap();
        state.fail_configure = true;
        state.fail_delete = true;
    }
    let error = harness
        .request(HarnessRequest::CreateSession(CreateSessionRequest {
            title: "Stuck".to_owned(),
            mode: Some(Mode::Chat),
            model: Some(backend.model_key()),
        }))
        .await
        .unwrap_err();
    assert_eq!(error.code, "conflict", "the original failure stays primary");
    let leftover = backend.thread_ids();
    assert_eq!(leftover.len(), 1);
    assert!(
        error
            .causes
            .iter()
            .any(|cause| cause.contains(&leftover[0].to_string()) && cause.contains("storage")),
        "the client must learn the conversation remains: {error:?}"
    );
}

#[tokio::test]
async fn int_019_ask_user_question_is_answerable_over_the_bridge() {
    let backend = MockGateway::new();
    let mut harness = Harness::initialized(backend.clone(), fast_config()).await;
    let session_id = harness.create_session().await;
    harness.send_turn(session_id, "ASK_USER").await.unwrap();

    let (prompt_id, question, choices, other) = harness
        .next_event(session_id, |event| match event {
            TurnEvent::PromptRequired {
                prompt_id,
                question,
                choices,
                other,
                ..
            } => Some((*prompt_id, question.clone(), choices.clone(), *other)),
            _ => None,
        })
        .await;
    assert!(question.starts_with("question-"));
    assert_eq!(choices.len(), 1);
    assert!(other);

    // The same gateway prompt id is visible in the session detail.
    let Ok(HarnessResult::GetSession(detail)) = harness
        .request(HarnessRequest::GetSession(GetSessionRequest { session_id }))
        .await
    else {
        panic!("get_session failed");
    };
    assert_eq!(detail.pending_prompts.len(), 1);
    assert_eq!(detail.pending_prompts[0].prompt_id, prompt_id);
    assert_eq!(detail.pending_prompts[0].question, question);

    // A prompt the gateway does not know is refused with the gateway's error.
    let unknown = harness
        .request(HarnessRequest::AnswerPrompt(AnswerPromptRequest {
            session_id,
            prompt_id: Uuid::new_v4(),
            answer: PromptReply::Decline,
        }))
        .await
        .unwrap_err();
    assert_eq!(unknown.code, "not_found");

    let answer_text = format!("week-{}", Uuid::new_v4().simple());
    let Ok(HarnessResult::AnswerPrompt(answered)) = harness
        .request(HarnessRequest::AnswerPrompt(AnswerPromptRequest {
            session_id,
            prompt_id,
            answer: PromptReply::Text {
                text: answer_text.clone(),
            },
        }))
        .await
    else {
        panic!("answer_prompt failed");
    };
    assert_eq!(
        (answered.session_id, answered.prompt_id),
        (session_id, prompt_id)
    );
    assert_eq!(
        backend.state.lock().unwrap().answers,
        vec![(
            session_id,
            prompt_id,
            PromptAnswer::Text {
                text: answer_text.clone()
            }
        )]
    );

    // The turn then finishes with the model's reply to that answer.
    let mut reply = String::new();
    let state = harness
        .next_event(session_id, |event| match event {
            TurnEvent::TextDelta { delta, .. } => {
                reply.push_str(delta);
                None
            }
            TurnEvent::TurnComplete { state, .. } => Some(state.clone()),
            _ => None,
        })
        .await;
    assert_eq!(state, RunState::Complete);
    assert_eq!(reply, format!("answered:{answer_text}"));
}

#[tokio::test]
async fn int_019_prompt_requests_decode_from_the_wire() {
    use a206_localharness::proto::{DecodedRequest, decode_request};
    let session = Uuid::new_v4();
    let prompt = Uuid::new_v4();
    for (answer, expected) in [
        (
            json!({"type": "choice", "index": 2}),
            PromptAnswer::Choice { index: 2 },
        ),
        (
            json!({"type": "text", "text": "next week"}),
            PromptAnswer::Text {
                text: "next week".to_owned(),
            },
        ),
        (json!({"type": "decline"}), PromptAnswer::Decline),
    ] {
        let frame = json!({
            "id": "p",
            "method": "answer_prompt",
            "params": {"session_id": session, "prompt_id": prompt, "answer": answer},
        });
        let Ok(DecodedRequest::Ok(wire)) = decode_request(frame.to_string().as_bytes()) else {
            panic!("answer_prompt must decode");
        };
        let HarnessRequest::AnswerPrompt(request) = wire.request else {
            panic!("expected AnswerPrompt");
        };
        assert_eq!((request.session_id, request.prompt_id), (session, prompt));
        assert_eq!(request.answer.into_answer(), expected);
    }
}

#[tokio::test]
async fn int_019_turns_never_take_the_slots_control_commands_need() {
    // The gateway serves 16 requests per connection; a turn holds one until it ends.
    const GATEWAY_SLOTS: usize = 16;
    let backend = ConnectionLimited {
        inner: MockGateway::new(),
        slots: Arc::new(Semaphore::new(GATEWAY_SLOTS)),
    };
    let config = fast_config();
    let capacity = config.turn_slots.capacity();
    assert!(
        capacity < GATEWAY_SLOTS,
        "the turn budget must leave request slots free"
    );
    let mut harness = Harness::initialized(backend.clone(), config).await;

    // Start turns until the bridge refuses one; each waits for an approval.
    let mut sessions = Vec::new();
    let mut approvals = Vec::new();
    loop {
        let session_id = harness.create_session().await;
        match harness.send_turn(session_id, "Run tool").await {
            Ok(_) => sessions.push(session_id),
            Err(refused) => {
                assert_eq!(refused.code, "unavailable");
                assert!(
                    refused.message.contains(&capacity.to_string()),
                    "{refused:?}"
                );
                break;
            }
        }
        assert!(sessions.len() <= GATEWAY_SLOTS, "the budget never filled");
    }
    assert_eq!(sessions.len(), capacity);

    // Every running turn waits on an approval, so all of their `Send` calls stay open.
    for session_id in &sessions {
        approvals.push(
            harness
                .next_event(*session_id, |event| match event {
                    TurnEvent::ApprovalRequired {
                        approval_id,
                        digest,
                        ..
                    } => Some((*approval_id, digest.clone())),
                    _ => None,
                })
                .await,
        );
    }

    // The decision that unblocks a turn still reaches the gateway.
    let (approval_id, digest) = approvals[0].clone();
    let resolved = tokio::time::timeout(
        Duration::from_secs(10),
        harness.request(HarnessRequest::ResolveApproval(ResolveApprovalRequest {
            session_id: sessions[0],
            approval_id,
            digest,
            decision: ApprovalDecision::Approve,
        })),
    )
    .await
    .expect("approval decision was starved of a gateway request slot");
    assert!(matches!(resolved, Ok(HarnessResult::ResolveApproval(_))));

    // So does a cancellation of another waiting turn.
    let cancelled = tokio::time::timeout(
        Duration::from_secs(10),
        harness.request(HarnessRequest::CancelTurn(CancelTurnRequest {
            session_id: sessions[1],
            turn_id: None,
        })),
    )
    .await
    .expect("cancellation was starved of a gateway request slot");
    assert!(matches!(cancelled, Ok(HarnessResult::CancelTurn(_))));

    // The finished turn frees its slot for a new one.
    harness
        .next_event(sessions[0], |event| {
            matches!(event, TurnEvent::TurnComplete { .. }).then_some(())
        })
        .await;
    let again = harness.create_session().await;
    harness
        .send_turn(again, "Run tool")
        .await
        .expect("a finished turn must release its slot");
    harness.bridge.shutdown().await;
}

#[tokio::test]
async fn int_019_turn_budget_is_shared_by_every_connection_of_a_config() {
    let backend = MockGateway::new();
    let config = BridgeConfig {
        turn_slots: a206_localharness::bridge::TurnSlots::new(1),
        ..fast_config()
    };
    let mut first = Harness::initialized(backend.clone(), config.clone()).await;
    let mut second = Harness::initialized(backend.clone(), config).await;
    let session_a = first.create_session().await;
    let session_b = second.create_session().await;

    first.send_turn(session_a, "Run tool").await.unwrap();
    let refused = second.send_turn(session_b, "Run tool").await.unwrap_err();
    assert_eq!(refused.code, "unavailable");

    first.bridge.shutdown().await;
    second
        .send_turn(session_b, "Run tool")
        .await
        .expect("shutting the first connection down returns its slot");
    second.bridge.shutdown().await;
}

// ---------------------------------------------------------------------------
// WebSocket server shutdown and unauthenticated-connection bounds.
// ---------------------------------------------------------------------------

type ClientSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_authenticated(
    handshake: &a206_localharness::proto::WsStartupHandshake,
) -> ClientSocket {
    let mut req = handshake.url.clone().into_client_request().unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", handshake.token)).unwrap(),
    );
    tokio_tungstenite::connect_async(req).await.unwrap().0
}

async fn ws_request<S>(ws: &mut S, request: HarnessRequest) -> HarnessResult
where
    S: futures_util::Sink<WsMessage, Error = tungstenite::Error>
        + futures_util::Stream<Item = Result<WsMessage, tungstenite::Error>>
        + Unpin,
{
    let wire = WireRequest {
        id: Uuid::new_v4().to_string(),
        request,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&wire).unwrap().into(),
    ))
    .await
    .unwrap();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("no response")
            .expect("socket closed")
            .unwrap();
        if let WsMessage::Text(text) = frame
            && let WireServerMessage::Response(response) = serde_json::from_str(&text).unwrap()
            && response.id == wire.id
        {
            return response.result.expect("request failed");
        }
    }
}

#[tokio::test]
async fn int_019_ws_shutdown_closes_idle_clients_and_stops_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = BoundWsServer::bind(dir.path(), loopback, MockGateway::new(), fast_config())
        .await
        .unwrap();
    let handshake = server.handshake();
    let server_task = tokio::spawn(server.serve());

    let mut requester = connect_authenticated(&handshake).await;
    let mut idle = connect_authenticated(&handshake).await;
    // The idle client proved itself and then stays silent.
    ws_request(
        &mut idle,
        HarnessRequest::Initialize(InitializeRequest {
            protocol_version: PROTOCOL_VERSION,
            client_name: None,
            client_version: None,
        }),
    )
    .await;

    let acknowledged = ws_request(
        &mut requester,
        HarnessRequest::Shutdown(ShutdownRequest::default()),
    )
    .await;
    assert!(matches!(acknowledged, HarnessResult::Shutdown { ok: true }));

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("an idle client kept the server from shutting down")
        .unwrap()
        .unwrap();
    // Both the requester and the idle client receive a proper WebSocket Close frame.
    let end = tokio::time::timeout(Duration::from_secs(10), idle.next())
        .await
        .expect("idle client socket was left open");
    assert!(
        matches!(end, Some(Ok(WsMessage::Close(_)))),
        "expected a WebSocket Close frame for idle client, got {end:?}"
    );
    let requester_end = tokio::time::timeout(Duration::from_secs(10), requester.next())
        .await
        .expect("requester socket was left open");
    assert!(
        matches!(requester_end, Some(Ok(WsMessage::Close(_)))),
        "expected a WebSocket Close frame for requester, got {requester_end:?}"
    );
}

#[tokio::test]
async fn int_019_ws_shutdown_delivers_cancelled_turn_and_close_frame() {
    for peer_initiated in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let backend = MockGateway::new();
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let server = BoundWsServer::bind(dir.path(), loopback, backend.clone(), fast_config())
            .await
            .unwrap();
        let handshake = server.handshake();
        let server_task = tokio::spawn(server.serve());

        let mut reader = connect_authenticated(&handshake).await;
        ws_request(
            &mut reader,
            HarnessRequest::Initialize(InitializeRequest {
                protocol_version: PROTOCOL_VERSION,
                client_name: None,
                client_version: None,
            }),
        )
        .await;
        let HarnessResult::CreateSession(summary) = ws_request(
            &mut reader,
            HarnessRequest::CreateSession(CreateSessionRequest {
                title: "graceful shutdown".to_owned(),
                mode: Some(Mode::Chat),
                model: None,
            }),
        )
        .await
        else {
            panic!("create_session failed");
        };
        let HarnessResult::SendTurn(accepted) = ws_request(
            &mut reader,
            HarnessRequest::SendTurn(SendTurnRequest {
                session_id: summary.session_id,
                text: "WAIT_FOR_CANCEL".to_owned(),
                attachments: Vec::new(),
            }),
        )
        .await
        else {
            panic!("send_turn failed");
        };
        wait_until(|| backend.thread(summary.session_id).state == RunState::Running).await;

        let mut saw_shutdown_ack = false;
        let mut stopper = if peer_initiated {
            let mut stopper = connect_authenticated(&handshake).await;
            let acknowledged = ws_request(
                &mut stopper,
                HarnessRequest::Shutdown(ShutdownRequest::default()),
            )
            .await;
            assert!(matches!(acknowledged, HarnessResult::Shutdown { ok: true }));
            saw_shutdown_ack = true;
            Some(stopper)
        } else {
            let wire = WireRequest {
                id: "self-shutdown".to_owned(),
                request: HarnessRequest::Shutdown(ShutdownRequest::default()),
            };
            reader
                .send(WsMessage::Text(
                    serde_json::to_string(&wire).unwrap().into(),
                ))
                .await
                .unwrap();
            None
        };

        let mut saw_cancelled = false;
        let mut saw_close = false;
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(frame) = reader.next().await {
                match frame.expect("unexpected WebSocket read error on orderly shutdown") {
                    WsMessage::Text(text) => {
                        let msg: WireServerMessage = serde_json::from_str(&text).unwrap();
                        match msg {
                            WireServerMessage::Response(resp)
                                if resp.id == "self-shutdown"
                                    && matches!(
                                        resp.result,
                                        Some(HarnessResult::Shutdown { ok: true })
                                    ) =>
                            {
                                saw_shutdown_ack = true;
                            }
                            WireServerMessage::Event(ev)
                                if ev.session_id == summary.session_id
                                    && ev.turn_id == accepted.turn_id
                                    && matches!(
                                        ev.payload,
                                        TurnEvent::TurnComplete {
                                            state: RunState::Cancelled,
                                            ..
                                        }
                                    ) =>
                            {
                                saw_cancelled = true;
                            }
                            _ => {}
                        }
                    }
                    WsMessage::Close(_) => {
                        saw_close = true;
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("reader did not receive orderly shutdown frames");

        assert!(
            saw_shutdown_ack,
            "missing Shutdown response (peer_initiated={peer_initiated})"
        );
        assert!(
            saw_cancelled,
            "missing terminal Cancelled event on orderly shutdown (peer_initiated={peer_initiated})"
        );
        assert!(
            saw_close,
            "missing WebSocket Close frame on orderly shutdown (peer_initiated={peer_initiated})"
        );
        if let Some(stopper) = stopper.as_mut() {
            let stopper_end = tokio::time::timeout(Duration::from_secs(10), stopper.next())
                .await
                .expect("stopper socket was left open");
            assert!(
                matches!(stopper_end, Some(Ok(WsMessage::Close(_)))),
                "expected a WebSocket Close frame for stopper, got {stopper_end:?}"
            );
        }

        tokio::time::timeout(Duration::from_secs(10), server_task)
            .await
            .expect("server did not stop")
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn int_019_ws_shutdown_signal_cancels_active_turns_of_connected_clients() {
    let dir = tempfile::tempdir().unwrap();
    let backend = MockGateway::new();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = BoundWsServer::bind(dir.path(), loopback, backend.clone(), fast_config())
        .await
        .unwrap();
    let handshake = server.handshake();
    let stop = Arc::new(Notify::new());
    let stop_rx = stop.clone();
    let server_task = tokio::spawn(async move { server.serve_until(stop_rx.notified()).await });

    let mut client = connect_authenticated(&handshake).await;
    ws_request(
        &mut client,
        HarnessRequest::Initialize(InitializeRequest {
            protocol_version: PROTOCOL_VERSION,
            client_name: None,
            client_version: None,
        }),
    )
    .await;
    let HarnessResult::CreateSession(summary) = ws_request(
        &mut client,
        HarnessRequest::CreateSession(CreateSessionRequest {
            title: "ws turn".to_owned(),
            mode: Some(Mode::Chat),
            model: None,
        }),
    )
    .await
    else {
        panic!("create_session failed");
    };
    ws_request(
        &mut client,
        HarnessRequest::SendTurn(SendTurnRequest {
            session_id: summary.session_id,
            text: "WAIT_FOR_CANCEL".to_owned(),
            attachments: Vec::new(),
        }),
    )
    .await;
    wait_until(|| backend.thread(summary.session_id).state == RunState::Running).await;

    stop.notify_waiters();
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server did not stop")
        .unwrap()
        .unwrap();
    assert!(
        backend.cancel_count() >= 1,
        "handlers must cancel their own turns on shutdown"
    );
}

#[tokio::test]
async fn int_019_ws_unauthenticated_sockets_are_capped_and_never_block_clients() {
    let dir = tempfile::tempdir().unwrap();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let cap = 2;
    let server = BoundWsServer::bind(dir.path(), loopback, MockGateway::new(), fast_config())
        .await
        .unwrap()
        .with_limits(WsLimits {
            handshake_timeout: Duration::from_secs(30),
            max_pending_handshakes: cap,
            drain_timeout: Duration::from_secs(2),
        });
    let handshake = server.handshake();
    let addr = server.local_addr();
    let stop = Arc::new(Notify::new());
    let stop_rx = stop.clone();
    let server_task = tokio::spawn(async move { server.serve_until(stop_rx.notified()).await });

    // Sockets that never send an upgrade request fill the pending-handshake cap.
    let mut idle = Vec::new();
    for _ in 0..cap {
        idle.push(tokio::net::TcpStream::connect(addr).await.unwrap());
    }
    // One more is refused at once: the server closes it without a response.
    let mut refused = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::io::AsyncReadExt::read(&mut refused, &mut byte),
    )
    .await
    .expect("an over-cap socket was left waiting");
    assert!(matches!(read, Ok(0) | Err(_)), "unexpected data: {read:?}");

    // Shutting down still ends the server while idle sockets are pending.
    stop.notify_waiters();
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("pending handshakes blocked shutdown")
        .unwrap()
        .unwrap();
    drop(handshake);
    drop(idle);
}

#[tokio::test]
async fn int_019_ws_stalled_handshakes_time_out_and_free_their_slot() {
    let dir = tempfile::tempdir().unwrap();
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = BoundWsServer::bind(dir.path(), loopback, MockGateway::new(), fast_config())
        .await
        .unwrap()
        .with_limits(WsLimits {
            handshake_timeout: Duration::from_millis(100),
            max_pending_handshakes: 1,
            drain_timeout: Duration::from_secs(2),
        });
    let handshake = server.handshake();
    let addr = server.local_addr();
    let stop = Arc::new(Notify::new());
    let stop_rx = stop.clone();
    let server_task = tokio::spawn(async move { server.serve_until(stop_rx.notified()).await });

    // A socket that never completes the upgrade is closed by the server.
    let mut stalled = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::io::AsyncReadExt::read(&mut stalled, &mut byte),
    )
    .await
    .expect("a stalled handshake was never timed out");
    assert!(matches!(read, Ok(0) | Err(_)), "unexpected data: {read:?}");

    // Its slot is free again, so a real client connects and works.
    let mut client = connect_authenticated(&handshake).await;
    let result = ws_request(
        &mut client,
        HarnessRequest::Initialize(InitializeRequest {
            protocol_version: PROTOCOL_VERSION,
            client_name: None,
            client_version: None,
        }),
    )
    .await;
    assert!(matches!(result, HarnessResult::Initialize(_)));

    stop.notify_waiters();
    server_task.await.unwrap().unwrap();
}

/// Wrapper around `MockGateway` that rejects `Send` when the conversation is
/// already running, matching the real gateway's busy check.
#[derive(Clone)]
struct BusyRejectingGateway {
    inner: MockGateway,
    delay_busy_gate: Option<Arc<Notify>>,
    busy_rejected: Arc<AtomicUsize>,
    cancel_commands: Arc<AtomicUsize>,
}

impl BusyRejectingGateway {
    fn new(inner: MockGateway, delay_busy_gate: Option<Arc<Notify>>) -> Self {
        Self {
            inner,
            delay_busy_gate,
            busy_rejected: Arc::new(AtomicUsize::new(0)),
            cancel_commands: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl HarnessBackend for BusyRejectingGateway {
    async fn call(&self, command: Command) -> Result<Reply, BackendError> {
        match &command {
            Command::CancelRun { .. } | Command::CancelRunOf { .. } => {
                self.cancel_commands.fetch_add(1, Ordering::SeqCst);
            }
            Command::Send { thread, .. }
                if self.inner.thread(*thread).state == RunState::Running =>
            {
                self.busy_rejected.fetch_add(1, Ordering::SeqCst);
                if let Some(gate) = &self.delay_busy_gate {
                    gate.notified().await;
                }
                return Ok(Reply::Error(ErrorReport::new(
                    ErrorKind::Conflict,
                    "conversation already has an active run",
                )));
            }
            _ => {}
        }
        self.inner.call(command).await
    }
}

#[tokio::test]
async fn int_019_ws_shutdown_after_rejected_busy_send_never_cancels_external_run() {
    let dir = tempfile::tempdir().unwrap();
    let inner = MockGateway::new();
    let backend = BusyRejectingGateway::new(inner.clone(), None);

    // Create a conversation and start a run outside both WebSocket clients.
    let Ok(Reply::Thread(thread)) = inner
        .call(Command::CreateThread {
            title: "desktop run".to_owned(),
            mode: Mode::Chat,
        })
        .await
    else {
        panic!("create_thread failed");
    };
    let session_id = thread.id;
    let external_run = {
        let inner = inner.clone();
        tokio::spawn(async move {
            inner
                .call(Command::Send {
                    thread: session_id,
                    text: "WAIT_FOR_CANCEL".to_owned(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                })
                .await
        })
    };
    wait_until(|| inner.thread(session_id).state == RunState::Running).await;

    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = BoundWsServer::bind(dir.path(), loopback, backend.clone(), fast_config())
        .await
        .unwrap();
    let handshake = server.handshake();
    let server_task = tokio::spawn(server.serve());

    let mut client_a = connect_authenticated(&handshake).await;
    let mut client_b = connect_authenticated(&handshake).await;
    for client in [&mut client_a, &mut client_b] {
        ws_request(
            client,
            HarnessRequest::Initialize(InitializeRequest {
                protocol_version: PROTOCOL_VERSION,
                client_name: None,
                client_version: None,
            }),
        )
        .await;
    }

    // Client A sends to the busy conversation, receives the conflict error,
    // and then stays completely idle (no further requests to trigger reaping).
    ws_request(
        &mut client_a,
        HarnessRequest::SendTurn(SendTurnRequest {
            session_id,
            text: "should be rejected".to_owned(),
            attachments: Vec::new(),
        }),
    )
    .await;
    let rejected_code = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let frame = client_a.next().await.expect("socket closed").unwrap();
            if let WsMessage::Text(text) = frame
                && let WireServerMessage::Event(event) = serde_json::from_str(&text).unwrap()
                && let TurnEvent::Error { error } = event.payload
            {
                return error.code;
            }
        }
    })
    .await
    .expect("client A did not receive busy error");
    assert_eq!(rejected_code, "conflict");
    assert_eq!(backend.busy_rejected.load(Ordering::SeqCst), 1);

    // Client B shuts down the server while client A remains idle.
    let acknowledged = ws_request(
        &mut client_b,
        HarnessRequest::Shutdown(ShutdownRequest::default()),
    )
    .await;
    assert!(matches!(acknowledged, HarnessResult::Shutdown { ok: true }));
    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server did not stop")
        .unwrap()
        .unwrap();

    // The external run must not have been cancelled.
    assert_eq!(backend.cancel_commands.load(Ordering::SeqCst), 0);
    assert_eq!(inner.cancel_count(), 0);
    assert!(!external_run.is_finished());
    assert_eq!(inner.thread(session_id).state, RunState::Running);

    // Clean up the external run.
    inner
        .call(Command::CancelRun { thread: session_id })
        .await
        .unwrap();
    external_run.await.unwrap().unwrap();
}

#[tokio::test]
async fn int_019_shutdown_with_unresolved_send_never_issues_conversation_wide_cancel() {
    let inner = MockGateway::new();
    let gate = Arc::new(Notify::new());
    let backend = BusyRejectingGateway::new(inner.clone(), Some(gate.clone()));
    let mut harness = Harness::initialized(backend.clone(), fast_config()).await;
    let session_id = harness.create_session().await;

    let external_run = {
        let inner = inner.clone();
        tokio::spawn(async move {
            inner
                .call(Command::Send {
                    thread: session_id,
                    text: "WAIT_FOR_CANCEL".to_owned(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                })
                .await
        })
    };
    wait_until(|| inner.thread(session_id).state == RunState::Running).await;

    harness.send_turn(session_id, "delayed busy").await.unwrap();
    wait_until(|| backend.busy_rejected.load(Ordering::SeqCst) == 1).await;

    // Start shutdown while the rejected `Send` task is still unfinished and
    // has no originating message.
    let shutdown_task = tokio::spawn(async move {
        harness.bridge.shutdown().await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(backend.cancel_commands.load(Ordering::SeqCst), 0);
    assert_eq!(inner.cancel_count(), 0);
    assert!(!external_run.is_finished());

    // Let the delayed busy rejection complete; shutdown must finish cleanly
    // without touching the external run.
    gate.notify_waiters();
    tokio::time::timeout(Duration::from_secs(10), shutdown_task)
        .await
        .expect("shutdown did not finish")
        .unwrap();
    assert_eq!(backend.cancel_commands.load(Ordering::SeqCst), 0);
    assert_eq!(inner.cancel_count(), 0);
    assert!(!external_run.is_finished());
    assert_eq!(inner.thread(session_id).state, RunState::Running);

    inner
        .call(Command::CancelRun { thread: session_id })
        .await
        .unwrap();
    external_run.await.unwrap().unwrap();
}

/// Backend that emits a fresh 32 KiB assistant message on every snapshot while
/// streaming is active so a stalled WebSocket client quickly fills both its
/// kernel send buffer and the bridge event channel.
#[derive(Clone)]
struct FloodingGateway {
    inner: MockGateway,
    streaming: Arc<AtomicBool>,
    start_streaming: Arc<Notify>,
    snapshot_polls: Arc<AtomicUsize>,
    stream_thread: Arc<Mutex<Option<Id>>>,
    chunk: Arc<str>,
}

impl FloodingGateway {
    fn new(inner: MockGateway) -> Self {
        Self {
            inner,
            streaming: Arc::new(AtomicBool::new(false)),
            start_streaming: Arc::new(Notify::new()),
            snapshot_polls: Arc::new(AtomicUsize::new(0)),
            stream_thread: Arc::new(Mutex::new(None)),
            chunk: Arc::from("x".repeat(32 * 1024)),
        }
    }
}

impl HarnessBackend for FloodingGateway {
    async fn call(&self, command: Command) -> Result<Reply, BackendError> {
        match command {
            Command::Send { thread, text, .. } => {
                let user_msg = Message::new(Role::User, text, 1, CodingBackend::Native);
                {
                    let mut s = self.inner.state.lock().unwrap();
                    s.cancelled_threads.remove(&thread);
                }
                self.inner.record_change(thread, |t| {
                    t.messages.push(user_msg);
                    t.state = RunState::Running;
                });
                *self.stream_thread.lock().unwrap() = Some(thread);
                self.start_streaming.notified().await;
                self.streaming.store(true, Ordering::SeqCst);

                loop {
                    if self
                        .inner
                        .state
                        .lock()
                        .unwrap()
                        .cancelled_threads
                        .contains(&thread)
                    {
                        break;
                    }
                    tokio::select! {
                        () = self.inner.cancelled_notify.notified() => {}
                        () = tokio::time::sleep(Duration::from_millis(5)) => {}
                    }
                }
                self.streaming.store(false, Ordering::SeqCst);
                self.inner.record_change(thread, |t| {
                    t.state = RunState::Cancelled;
                });
                Ok(Reply::Thread(Box::new(self.inner.thread(thread))))
            }
            Command::Events { .. } => {
                if self.streaming.load(Ordering::SeqCst)
                    && let Some(thread_id) = *self.stream_thread.lock().unwrap()
                {
                    let mut s = self.inner.state.lock().unwrap();
                    s.last_event += 1;
                    let seq = s.last_event;
                    return Ok(Reply::Events(vec![Event {
                        sequence: seq,
                        at: seq,
                        kind: EventKind::ThreadChanged { id: thread_id },
                    }]));
                }
                self.inner.call(command).await
            }
            Command::Snapshot => {
                if self.streaming.load(Ordering::SeqCst)
                    && let Some(thread_id) = *self.stream_thread.lock().unwrap()
                {
                    self.snapshot_polls.fetch_add(1, Ordering::SeqCst);
                    let chunk = self.chunk.to_string();
                    self.inner.record_change(thread_id, |t| {
                        // Replace previous assistant chunks so each snapshot stays small.
                        t.messages.retain(|m| m.role == Role::User);
                        t.messages.push(Message::new(
                            Role::Assistant,
                            chunk,
                            2,
                            CodingBackend::Native,
                        ));
                    });
                }
                self.inner.call(command).await
            }
            other => self.inner.call(other).await,
        }
    }
}

#[tokio::test]
async fn int_019_ws_shutdown_interrupts_stalled_writer_and_cancels_active_turn() {
    let dir = tempfile::tempdir().unwrap();
    let inner = MockGateway::new();
    let backend = FloodingGateway::new(inner.clone());
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let drain_timeout = Duration::from_secs(5);
    let server = BoundWsServer::bind(dir.path(), loopback, backend.clone(), fast_config())
        .await
        .unwrap()
        .with_limits(WsLimits {
            handshake_timeout: Duration::from_secs(5),
            max_pending_handshakes: 8,
            drain_timeout,
        });
    let handshake = server.handshake();
    let addr = server.local_addr();
    let server_task = tokio::spawn(server.serve());

    // Open the stalled client with a tiny receive buffer so the server's
    // loopback send buffer fills quickly when the client stops reading.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).ok();
    let tcp_stream = socket.connect(addr).await.unwrap();
    let mut req = handshake.url.clone().into_client_request().unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", handshake.token)).unwrap(),
    );
    let (mut stalled_ws, _) = tokio_tungstenite::client_async(req, tcp_stream)
        .await
        .unwrap();

    ws_request(
        &mut stalled_ws,
        HarnessRequest::Initialize(InitializeRequest {
            protocol_version: PROTOCOL_VERSION,
            client_name: None,
            client_version: None,
        }),
    )
    .await;
    let HarnessResult::CreateSession(summary) = ws_request(
        &mut stalled_ws,
        HarnessRequest::CreateSession(CreateSessionRequest {
            title: "stalled writer".to_owned(),
            mode: Some(Mode::Chat),
            model: None,
        }),
    )
    .await
    else {
        panic!("create_session failed");
    };
    ws_request(
        &mut stalled_ws,
        HarnessRequest::SendTurn(SendTurnRequest {
            session_id: summary.session_id,
            text: "WAIT_FOR_CANCEL".to_owned(),
            attachments: Vec::new(),
        }),
    )
    .await;
    wait_until(|| inner.thread(summary.session_id).state == RunState::Running).await;

    // Start streaming and stop reading on `stalled_ws` completely.
    backend.start_streaming.notify_waiters();
    wait_until(|| backend.snapshot_polls.load(Ordering::SeqCst) > 0).await;

    // Wait until snapshot polling stalls, meaning both `event_rx` and the
    // kernel TCP send buffer are full and `ws.rs` is blocked writing.
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut last = backend.snapshot_polls.load(Ordering::SeqCst);
        let mut unchanged_since = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let now = backend.snapshot_polls.load(Ordering::SeqCst);
            if now != last {
                last = now;
                unchanged_since = tokio::time::Instant::now();
            } else if unchanged_since.elapsed() >= Duration::from_millis(150) {
                break;
            }
        }
    })
    .await
    .expect("writer never stalled while streaming to an unread socket");

    // A second client shuts down the server.
    let mut stopper = connect_authenticated(&handshake).await;
    let shutdown_started = tokio::time::Instant::now();
    let acknowledged = ws_request(
        &mut stopper,
        HarnessRequest::Shutdown(ShutdownRequest::default()),
    )
    .await;
    assert!(matches!(acknowledged, HarnessResult::Shutdown { ok: true }));

    tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server did not stop")
        .unwrap()
        .unwrap();
    let elapsed = shutdown_started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown waited {elapsed:?} instead of interrupting the stalled write immediately"
    );
    assert!(
        inner.cancel_count() >= 1,
        "stalled handler must cancel its active turn on shutdown"
    );
    assert_eq!(inner.thread(summary.session_id).state, RunState::Cancelled);
    drop(stalled_ws);
}

// ---------------------------------------------------------------------------
// Stdio auto-framing regressions.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn int_019_stdio_leading_blank_line_and_initialize_in_one_write() {
    let backend = MockGateway::new();
    let (mut client_tx, server_rx) = tokio::io::duplex(8 * 1024);
    let (server_tx, client_rx) = tokio::io::duplex(8 * 1024);
    let server_task = tokio::spawn(serve_io(
        backend,
        server_rx,
        server_tx,
        fast_config(),
        StdioFraming::Auto,
    ));

    let init = json!({
        "id": "lead-init",
        "method": "initialize",
        "params": {
            "protocol_version": PROTOCOL_VERSION,
        }
    });
    let mut combined = b"\n".to_vec();
    combined.extend_from_slice(&serde_json::to_vec(&init).unwrap());
    combined.push(b'\n');
    client_tx.write_all(&combined).await.unwrap();
    client_tx.flush().await.unwrap();

    let mut rx = BufReader::new(client_rx);
    let mut rx_framing = StdioFraming::NewlineDelimited;
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => {
            assert_eq!(resp.id, "lead-init");
            assert!(
                matches!(resp.result, Some(HarnessResult::Initialize(_))),
                "unexpected initialize response: {resp:?}"
            );
        }
        other => panic!("expected Initialize response, got {other:?}"),
    }

    send_stdio_req(
        &mut client_tx,
        StdioFraming::NewlineDelimited,
        &WireRequest {
            id: "lead-stop".to_owned(),
            request: HarnessRequest::Shutdown(ShutdownRequest {}),
        },
    )
    .await;
    match recv_stdio_msg(&mut rx, &mut rx_framing).await {
        WireServerMessage::Response(resp) => {
            assert_eq!(resp.id, "lead-stop");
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
async fn int_019_stdio_auto_frame_handles_fragmented_binary_header_with_newline() {
    // 0x0a0a (2570 bytes) contains `\n` bytes before the 0x00 high bytes.
    // Even when split across reads, auto-detection must wait for all 4 bytes
    // and classify it as LengthPrefixedLe rather than NDJSON.
    let payload = vec![b'x'; 0x0a0a];
    let header = (payload.len() as u32).to_le_bytes();
    assert_eq!(header, [0x0a, 0x0a, 0x00, 0x00]);

    let (mut writer, reader) = tokio::io::duplex(16 * 1024);
    let writer_task = tokio::spawn(async move {
        writer.write_all(&header[..2]).await.unwrap();
        writer.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        writer.write_all(&header[2..]).await.unwrap();
        writer.write_all(&payload).await.unwrap();
        writer.flush().await.unwrap();
    });

    let mut buf_reader = BufReader::new(reader);
    let mut framing = StdioFraming::Auto;
    let received = read_frame(
        &mut buf_reader,
        &mut framing,
        a206_localharness::MAX_FRAME_BYTES,
    )
    .await
    .unwrap()
    .expect("expected binary frame");
    assert_eq!(framing, StdioFraming::LengthPrefixedLe);
    assert_eq!(received.len(), 0x0a0a);
    assert!(received.iter().all(|&b| b == b'x'));
    writer_task.await.unwrap();
}

#[tokio::test]
async fn int_019_stdio_auto_frame_skips_split_leading_blank_line() {
    // A blank line arriving in its own short read followed by a request must
    // still detect NDJSON and preserve the whole request.
    let body = br#"{"id":"s1","method":"list_sessions"}"#;
    let (mut writer, reader) = tokio::io::duplex(1024);
    let writer_task = tokio::spawn(async move {
        writer.write_all(b"\n").await.unwrap();
        writer.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        writer.write_all(body).await.unwrap();
        writer.write_all(b"\n").await.unwrap();
        writer.flush().await.unwrap();
    });

    let mut buf_reader = BufReader::new(reader);
    let mut framing = StdioFraming::Auto;
    let received = read_frame(
        &mut buf_reader,
        &mut framing,
        a206_localharness::MAX_FRAME_BYTES,
    )
    .await
    .unwrap()
    .expect("expected NDJSON frame");
    assert_eq!(framing, StdioFraming::NewlineDelimited);
    assert_eq!(received, body);
    writer_task.await.unwrap();
}
