//! Deterministic unit and mock-JSON-RPC tests for `agent206 acp` (`INT-017`, `INT-018`).
//!
//! All model IDs, provider IDs, effort levels and session IDs are generated at
//! runtime (zero hardcoded model names or catalogs).
use super::protocol::{
    CONFIG_MODE, CONFIG_MODEL, CONFIG_THOUGHT_LEVEL, EFFORT_AUTO, MAX_NAME, ProtocolError,
    SetSessionModelRequest, canonical_model_id, name, names, prepare_message,
};
use super::session::{POLL, appended};
use super::*;
use a206_core::{
    ApprovalDecision, ApprovalRequest, Capability, Catalog, CodingBackend, ErrorKind, ErrorReport,
    Event, EventKind, ImageAttachment, Message, Mode, ModelInfo, ModelKey, Project, PromptAnswer,
    ProviderApi, ProviderConfig, Role, RunState, Settings, Snapshot, Thread, UserPrompt,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn runtime_id(prefix: &str) -> String {
    format!("{prefix}-{}", Id::new_v4().simple())
}

fn call(id: &str, tool: &str, state: &str, output: Option<&str>) -> a206_core::ToolCall {
    serde_json::from_value(json!({
        "id": id,
        "tool": tool,
        "arguments": "{\"command\":\"ls\"}",
        "digest": format!("digest-{id}"),
        "state": state,
        "output": output,
    }))
    .unwrap()
}

/// Smallest valid PNG header accepted by `ImageType::sniff`.
fn png_b64() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
}

/// Smallest valid JPEG header accepted by `ImageType::sniff`.
fn jpeg_b64() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff\xe0\x00\x10JFIF")
}

/// Smallest valid GIF header accepted by `ImageType::sniff`.
fn gif_b64() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b"GIF89a\x01\x00\x01\x00")
}

/// Smallest valid WebP header accepted by `ImageType::sniff`.
fn webp_b64() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b"RIFF\x10\x00\x00\x00WEBPVP8 ")
}

/// In-memory multi-thread mock gateway backing ACP JSON-RPC tests.
#[derive(Clone)]
struct MockGateway {
    inner: Arc<Mutex<MockState>>,
    decided: Arc<tokio::sync::Notify>,
    prompt_answered: Arc<tokio::sync::Notify>,
    /// Held closed, image staging waits for it.
    staging: Option<Arc<tokio::sync::Notify>>,
    /// If true, `Send` runs until `CancelRunOf` cancels it.
    until_cancelled: bool,
    /// If true, `Send` ends and then the app starts another run before returning.
    app_after: bool,
    /// Scripted prompt scenario for `Send`.
    scenario: Scenario,
}

#[derive(Clone, Copy, Default)]
enum Scenario {
    /// Streams reasoning, text, and a tool call waiting for approval (existing INT-017 flow).
    #[default]
    ApprovalFlow,
    /// Echoes the user text immediately and completes.
    QuickEcho,
    /// Publishes an `ask_user` prompt and completes once answered.
    AskUserChoice { other: bool },
    /// Publishes a free-text `ask_user` prompt and completes once answered.
    AskUserOpen,
}

struct MockState {
    settings: Settings,
    threads: Vec<Thread>,
    projects: Vec<Project>,
    catalogs: Vec<Catalog>,
    last_event: u64,
    events: Vec<Event>,
    staged: usize,
    cancels: usize,
    origin: Option<Id>,
    decisions: Vec<(Id, String, ApprovalDecision)>,
    answers: Vec<(Id, PromptAnswer)>,
    commands: Vec<Command>,
}

impl MockGateway {
    fn new_single() -> Self {
        let mut thread = Thread::new("ACP".into(), Mode::Code);
        thread.messages.push(Message::new(
            Role::Assistant,
            "an earlier reply".into(),
            100,
            CodingBackend::Native,
        ));
        Self::with_threads(vec![thread], Scenario::ApprovalFlow)
    }

    fn with_threads(threads: Vec<Thread>, scenario: Scenario) -> Self {
        Self {
            inner: Arc::new(Mutex::new(MockState {
                settings: Settings::default(),
                threads,
                projects: Vec::new(),
                catalogs: Vec::new(),
                last_event: 0,
                events: Vec::new(),
                staged: 0,
                cancels: 0,
                origin: None,
                decisions: Vec::new(),
                answers: Vec::new(),
                commands: Vec::new(),
            })),
            decided: Arc::default(),
            prompt_answered: Arc::default(),
            staging: None,
            until_cancelled: false,
            app_after: false,
            scenario,
        }
    }

    fn first_id(&self) -> Id {
        self.inner.lock().unwrap().threads[0].id
    }

    fn add_project(&self, name: &str, root: &str) -> Project {
        let project = Project {
            id: Id::new_v4(),
            name: name.to_owned(),
            root: root.to_owned(),
            manager: Id::new_v4(),
        };
        self.inner.lock().unwrap().projects.push(project.clone());
        project
    }

    /// Add a provider and catalog using purely runtime-generated identifiers.
    fn add_catalog(
        &self,
        label: &str,
        models: Vec<(String, Vec<String>)>,
        expired: bool,
    ) -> (Id, Vec<ModelKey>) {
        let provider_id = Id::new_v4();
        let now = crate::provider::now();
        let (fetched_at, expires_at) = if expired {
            (now.saturating_sub(7200), now.saturating_sub(3600))
        } else {
            (now, now.saturating_add(3600))
        };
        let mut keys = Vec::new();
        let infos = models
            .into_iter()
            .map(|(model_name, efforts)| {
                let key = ModelKey {
                    provider: provider_id,
                    model: model_name.clone(),
                };
                keys.push(key.clone());
                ModelInfo {
                    key,
                    name: format!("Model {model_name}"),
                    context_limit: Some(64_000),
                    output_limit: Some(8_192),
                    input_cost_per_token: None,
                    output_cost_per_token: None,
                    reasoning: Some(!efforts.is_empty()),
                    reasoning_efforts: efforts,
                    reasoning_object: false,
                    image_input: Some(true),
                }
            })
            .collect();
        let mut state = self.inner.lock().unwrap();
        state.settings.providers.push(ProviderConfig {
            id: provider_id,
            label: label.to_owned(),
            base_url: "https://provider.invalid/v1".into(),
            credential: None,
            api: ProviderApi::default(),
            shared: false,
        });
        state.catalogs.push(Catalog {
            provider: provider_id,
            source: "mock-api".into(),
            fetched_at,
            expires_at,
            models: infos,
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        (provider_id, keys)
    }

    fn change(&self, thread_id: Id, edit: impl FnOnce(&mut Thread)) {
        let mut state = self.inner.lock().unwrap();
        if let Some(thread) = state.threads.iter_mut().find(|t| t.id == thread_id) {
            edit(thread);
            state.last_event += 1;
            let seq = state.last_event;
            state.events.push(Event {
                sequence: seq,
                at: 0,
                kind: EventKind::ThreadChanged { id: thread_id },
            });
        }
    }

    fn push_event(&self, kind: EventKind) {
        let mut state = self.inner.lock().unwrap();
        state.last_event += 1;
        let seq = state.last_event;
        state.events.push(Event {
            sequence: seq,
            at: 0,
            kind,
        });
    }

    fn thread_clone(&self, id: Id) -> Thread {
        self.inner
            .lock()
            .unwrap()
            .threads
            .iter()
            .find(|t| t.id == id)
            .unwrap()
            .clone()
    }

    async fn run_reply(&self, thread_id: Id, text: String) -> Reply {
        let user_msg = Message::new(Role::User, text.clone(), 200, CodingBackend::Native);
        let user_msg_id = user_msg.id;
        {
            let mut state = self.inner.lock().unwrap();
            state.origin = Some(user_msg_id);
        }
        self.change(thread_id, |thread| {
            thread.messages.push(user_msg);
            thread.state = RunState::Running;
        });

        if self.app_after {
            self.change(thread_id, |thread| thread.state = RunState::Complete);
            let ended = self.thread_clone(thread_id);
            let app = Message::new(
                Role::User,
                "from the app".into(),
                201,
                CodingBackend::Native,
            );
            {
                let mut state = self.inner.lock().unwrap();
                state.origin = Some(app.id);
            }
            self.change(thread_id, |thread| {
                thread.messages.push(app);
                thread.state = RunState::Running;
            });
            tokio::time::sleep(POLL * 6).await;
            return Reply::Thread(Box::new(ended));
        }

        if self.until_cancelled {
            self.change(thread_id, |thread| {
                thread.messages.push(Message::new(
                    Role::User,
                    "Focus on the client tests".into(),
                    201,
                    CodingBackend::Native,
                ));
            });
            while self.inner.lock().unwrap().cancels == 0 {
                tokio::time::sleep(POLL / 3).await;
            }
            self.change(thread_id, |thread| thread.state = RunState::Cancelled);
            return Reply::Thread(Box::new(self.thread_clone(thread_id)));
        }

        match self.scenario {
            Scenario::QuickEcho => {
                self.change(thread_id, |thread| {
                    thread.messages.push(Message::new(
                        Role::Assistant,
                        format!("Echo: {text}"),
                        202,
                        CodingBackend::Native,
                    ));
                    thread.state = RunState::Complete;
                });
                Reply::Thread(Box::new(self.thread_clone(thread_id)))
            }
            Scenario::AskUserChoice { other } => {
                tokio::time::sleep(POLL).await;
                let prompt_id = Id::new_v4();
                self.change(thread_id, |thread| {
                    thread.prompts.push(UserPrompt {
                        id: prompt_id,
                        call: "ask-1".into(),
                        question: "Which target should run?".into(),
                        choices: vec!["unit".into(), "integration".into()],
                        other,
                        requested_at: 201,
                    });
                });
                self.push_event(EventKind::PromptRequested {
                    thread: thread_id,
                    prompt: prompt_id,
                });
                self.prompt_answered.notified().await;
                let answer = self.inner.lock().unwrap().answers.last().unwrap().1.clone();
                self.change(thread_id, |thread| {
                    thread.prompts.clear();
                    thread.messages.push(Message::new(
                        Role::Assistant,
                        format!("Received: {answer:?}"),
                        202,
                        CodingBackend::Native,
                    ));
                    thread.state = RunState::Complete;
                });
                Reply::Thread(Box::new(self.thread_clone(thread_id)))
            }
            Scenario::AskUserOpen => {
                tokio::time::sleep(POLL).await;
                let prompt_id = Id::new_v4();
                self.change(thread_id, |thread| {
                    thread.prompts.push(UserPrompt {
                        id: prompt_id,
                        call: "ask-open".into(),
                        question: "Provide a release label".into(),
                        choices: Vec::new(),
                        other: true,
                        requested_at: 201,
                    });
                });
                self.push_event(EventKind::PromptRequested {
                    thread: thread_id,
                    prompt: prompt_id,
                });
                self.prompt_answered.notified().await;
                let answer = self.inner.lock().unwrap().answers.last().unwrap().1.clone();
                self.change(thread_id, |thread| {
                    thread.prompts.clear();
                    thread.messages.push(Message::new(
                        Role::Assistant,
                        format!("Label: {answer:?}"),
                        202,
                        CodingBackend::Native,
                    ));
                    thread.state = RunState::Complete;
                });
                Reply::Thread(Box::new(self.thread_clone(thread_id)))
            }
            Scenario::ApprovalFlow => {
                tokio::time::sleep(POLL * 2).await;
                let assistant = Message {
                    reasoning: "Looking around".into(),
                    text: "Hel".into(),
                    ..Message::new(Role::Assistant, String::new(), 201, CodingBackend::Native)
                };
                let msg_id = assistant.id;
                self.change(thread_id, |thread| thread.messages.push(assistant));
                tokio::time::sleep(POLL * 2).await;
                self.change(thread_id, |thread| {
                    let message = thread.messages.iter_mut().find(|m| m.id == msg_id).unwrap();
                    message.text = "Hello".into();
                    message.tool_calls =
                        vec![call("call-1", "execute_command", "awaiting_approval", None)];
                    thread.approvals.push(ApprovalRequest {
                        id: Id::new_v4(),
                        message: msg_id,
                        call: "call-1".into(),
                        tool: "execute_command".into(),
                        arguments: "{\"command\":\"ls\"}".into(),
                        digest: "digest-call-1".into(),
                        capabilities: BTreeSet::new(),
                        requested_at: 201,
                    });
                });
                self.decided.notified().await;
                let approved =
                    self.inner.lock().unwrap().decisions[0].2 == ApprovalDecision::Approve;
                self.change(thread_id, |thread| {
                    thread.approvals.clear();
                    let message = thread.messages.iter_mut().find(|m| m.id == msg_id).unwrap();
                    message.tool_calls = vec![if approved {
                        call("call-1", "execute_command", "succeeded", Some("README.md"))
                    } else {
                        call("call-1", "execute_command", "denied", Some("refused"))
                    }];
                    message.text = "Hello world".into();
                    thread.state = RunState::Complete;
                });
                Reply::Thread(Box::new(self.thread_clone(thread_id)))
            }
        }
    }
}

impl Gateway for MockGateway {
    async fn call(&self, body: Command) -> Option<Reply> {
        {
            self.inner.lock().unwrap().commands.push(body.clone());
        }
        match body {
            Command::Snapshot => {
                let state = self.inner.lock().unwrap();
                let snapshot: Snapshot = serde_json::from_value(json!({
                    "settings": state.settings,
                    "threads": state.threads,
                    "projects": state.projects,
                    "catalogs": state.catalogs,
                    "downloads": [],
                    "plugins": [],
                    "last_event": state.last_event,
                }))
                .unwrap();
                Some(Reply::Snapshot(Box::new(snapshot)))
            }
            Command::Events { after } => {
                let state = self.inner.lock().unwrap();
                Some(Reply::Events(
                    state
                        .events
                        .iter()
                        .filter(|e| e.sequence > after)
                        .cloned()
                        .collect(),
                ))
            }
            Command::CreateThread { title, mode } => {
                if mode.agent_only() {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::InvalidRequest,
                        "agent-only mode",
                    )));
                }
                let thread = Thread::new(title, mode);
                let mut state = self.inner.lock().unwrap();
                state.threads.push(thread.clone());
                Some(Reply::Thread(Box::new(thread)))
            }
            Command::RenameThread { id, title } => {
                let mut state = self.inner.lock().unwrap();
                let Some(thread) = state.threads.iter_mut().find(|t| t.id == id) else {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "thread not found",
                    )));
                };
                thread.title = title;
                Some(Reply::Ok)
            }
            Command::ConfigureThread {
                id,
                mode,
                model,
                subagent_models,
            } => {
                let mut state = self.inner.lock().unwrap();
                let now = crate::provider::now();
                if let Some(key) = &model {
                    let listed_live = state
                        .catalogs
                        .iter()
                        .any(|c| !c.stale(now) && c.models.iter().any(|m| &m.key == key));
                    if !listed_live {
                        return Some(Reply::Error(ErrorReport::new(
                            ErrorKind::Conflict,
                            "model is unavailable or expired",
                        )));
                    }
                }
                let Some(thread) = state.threads.iter_mut().find(|t| t.id == id) else {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "thread not found",
                    )));
                };
                if thread.mode != mode && thread.agent.is_some() {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::PermissionDenied,
                        "staffed conversation keeps its agent mode",
                    )));
                }
                thread.mode = mode;
                if thread.model != model {
                    thread.model = model;
                    thread.effort = None;
                }
                thread.subagent_models = subagent_models;
                Some(Reply::Thread(Box::new(thread.clone())))
            }
            Command::SetEffort { thread: id, effort } => {
                let mut state = self.inner.lock().unwrap();
                let Some(thread) = state.threads.iter_mut().find(|t| t.id == id) else {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "thread not found",
                    )));
                };
                thread.effort = effort;
                Some(Reply::Ok)
            }
            Command::CompactThread { thread: id } => {
                let state = self.inner.lock().unwrap();
                let Some(thread) = state.threads.iter().find(|t| t.id == id) else {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "thread not found",
                    )));
                };
                Some(Reply::Thread(Box::new(thread.clone())))
            }
            Command::PauseRun { .. } | Command::ResumeRun { .. } | Command::CancelRun { .. } => {
                Some(Reply::Ok)
            }
            Command::StageImage { name, data } => {
                if let Some(gate) = &self.staging {
                    gate.notified().await;
                }
                let media_type = a206_core::ImageType::sniff(&data)?;
                let mut state = self.inner.lock().unwrap();
                state.staged += 1;
                Some(Reply::Image(ImageAttachment {
                    name,
                    media_type,
                    digest: runtime_id("img"),
                    size: data.len() as u64,
                }))
            }
            Command::ResolveApproval {
                approval,
                digest,
                decision,
                ..
            } => {
                self.inner
                    .lock()
                    .unwrap()
                    .decisions
                    .push((approval, digest, decision));
                self.decided.notify_one();
                Some(Reply::Ok)
            }
            Command::AnswerPrompt { prompt, answer, .. } => {
                self.inner.lock().unwrap().answers.push((prompt, answer));
                self.prompt_answered.notify_one();
                Some(Reply::Ok)
            }
            Command::CancelRunOf { message, .. } => {
                let mut state = self.inner.lock().unwrap();
                if state.origin == Some(message) {
                    state.cancels += 1;
                    Some(Reply::Ok)
                } else {
                    None
                }
            }
            Command::Send { thread, text, .. } => Some(self.run_reply(thread, text).await),
            _ => None,
        }
    }
}

fn text_updates(updates: &[SessionUpdate], thought: bool) -> String {
    updates
        .iter()
        .filter_map(|update| match (update, thought) {
            (SessionUpdate::AgentMessageChunk(chunk), false)
            | (SessionUpdate::AgentThoughtChunk(chunk), true) => match &chunk.content {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Drive the pinned conversation from an editor answering permission requests with `option`.
async fn drive_pinned(
    gateway: MockGateway,
    option: &'static str,
) -> (StopReason, Vec<SessionUpdate>) {
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    let thread = gateway.first_id();
    tokio::spawn(serve_on(gateway, Some(thread), agent));
    let shown = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(Mutex::new(None));
    let (record, ask, done) = (shown.clone(), asked.clone(), stop.clone());
    agent_client_protocol::Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _connection| {
                record.lock().unwrap().push(notification.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _connection| {
                ask.lock().unwrap().push(request.tool_call);
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option)),
                ))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(editor, async move |connection| {
            let initialized = connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            assert!(initialized.agent_capabilities.prompt_capabilities.image);
            let session = connection
                .send_request(NewSessionRequest::new("/"))
                .block_task()
                .await?;
            let response = connection
                .send_request(PromptRequest::new(
                    session.session_id,
                    vec![
                        ContentBlock::from("List the files"),
                        ContentBlock::Image(ImageContent::new(png_b64(), "image/png")),
                        ContentBlock::Resource(EmbeddedResource::new(
                            EmbeddedResourceResource::TextResourceContents(
                                TextResourceContents::new("fn main() {}", "file:///main.rs"),
                            ),
                        )),
                    ],
                ))
                .block_task()
                .await?;
            *done.lock().unwrap() = Some(response.stop_reason);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(asked.lock().unwrap().len(), 1);
    let stop = stop.lock().unwrap().take().unwrap();
    let shown = shown.lock().unwrap().drain(..).collect();
    (stop, shown)
}

#[tokio::test]
async fn int017_editor_sees_reply_stream_and_decides_approvals() {
    let gateway = MockGateway::new_single();
    let (stop, shown) = drive_pinned(gateway.clone(), "allow").await;
    assert_eq!(stop, StopReason::EndTurn);
    assert_eq!(text_updates(&shown, false), "Hello world");
    assert!(
        shown
            .iter()
            .filter(|u| matches!(u, SessionUpdate::AgentMessageChunk(_)))
            .count()
            > 1,
        "the reply streamed in pieces"
    );
    assert_eq!(text_updates(&shown, true), "Looking around");
    let started = shown
        .iter()
        .find_map(|u| match u {
            SessionUpdate::ToolCall(call) => Some(call),
            _ => None,
        })
        .unwrap();
    assert!(started.tool_call_id.0.ends_with("/call-1"));
    assert_eq!(started.kind, ToolKind::Execute);
    assert_eq!(started.status, ToolCallStatus::Pending);
    let finished = shown
        .iter()
        .find_map(|u| match u {
            SessionUpdate::ToolCallUpdate(update) => Some(update),
            _ => None,
        })
        .unwrap();
    assert_eq!(finished.fields.status, Some(ToolCallStatus::Completed));

    let state = gateway.inner.lock().unwrap();
    assert_eq!(state.decisions.len(), 1);
    assert_eq!(state.decisions[0].1, "digest-call-1");
    assert_eq!(state.decisions[0].2, ApprovalDecision::Approve);

    let send_cmd = state
        .commands
        .iter()
        .find(|c| matches!(c, Command::Send { .. }))
        .unwrap();
    let Command::Send {
        text,
        attachments,
        images,
        ..
    } = send_cmd
    else {
        panic!("expected send command");
    };
    assert_eq!(text, "List the files");
    assert_eq!(attachments[0].name, "main.rs");
    assert_eq!(attachments[0].text, "fn main() {}");
    assert_eq!(images.len(), 1);
}

#[tokio::test]
async fn int017_refused_permission_denies_the_call() {
    let gateway = MockGateway::new_single();
    let (stop, shown) = drive_pinned(gateway.clone(), "deny").await;
    assert_eq!(stop, StopReason::EndTurn);
    assert_eq!(
        gateway.inner.lock().unwrap().decisions[0].2,
        ApprovalDecision::Deny
    );
    assert!(shown.iter().any(|u| matches!(
        u,
        SessionUpdate::ToolCallUpdate(update) if update.fields.status == Some(ToolCallStatus::Failed)
    )));
}

#[tokio::test]
async fn int017_prompt_cancelled_while_preparing_is_never_sent() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let gateway = MockGateway {
        staging: Some(gate.clone()),
        ..MockGateway::new_single()
    };
    let thread_id = gateway.first_id();
    gateway.change(thread_id, |thread| {
        thread.messages.push(Message::new(
            Role::User,
            "from the app".into(),
            101,
            CodingBackend::Native,
        ));
        thread.state = RunState::Running;
    });
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), Some(thread_id), agent));
    let stop = agent_client_protocol::Client
        .builder()
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = connection
                .send_request(NewSessionRequest::new("/"))
                .block_task()
                .await?
                .session_id;
            let reply = connection.send_request(PromptRequest::new(
                session.clone(),
                vec![
                    ContentBlock::from("Describe this"),
                    ContentBlock::Image(ImageContent::new(png_b64(), "image/png")),
                ],
            ));
            tokio::time::sleep(POLL).await;
            connection.send_notification(CancelNotification::new(session))?;
            tokio::time::sleep(POLL).await;
            gate.notify_one();
            Ok(reply.block_task().await?.stop_reason)
        })
        .await
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);
    let state = gateway.inner.lock().unwrap();
    assert_eq!(state.staged, 1);
    assert!(
        !state
            .commands
            .iter()
            .any(|c| matches!(c, Command::Send { .. }))
    );
    assert_eq!(state.cancels, 0);
}

#[tokio::test]
async fn int017_cancelling_stops_only_prompts_own_run() {
    let gateway = MockGateway {
        until_cancelled: true,
        ..MockGateway::new_single()
    };
    let thread_id = gateway.first_id();
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), Some(thread_id), agent));
    let stop = agent_client_protocol::Client
        .builder()
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = connection
                .send_request(NewSessionRequest::new("/"))
                .block_task()
                .await?
                .session_id;
            let reply = connection.send_request(PromptRequest::new(
                session.clone(),
                vec![ContentBlock::from("Take your time")],
            ));
            tokio::time::sleep(POLL * 2).await;
            connection.send_notification(CancelNotification::new(session))?;
            Ok(reply.block_task().await?.stop_reason)
        })
        .await
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);
    assert_eq!(gateway.inner.lock().unwrap().cancels, 1);
}

#[tokio::test]
async fn int017_late_cancel_leaves_app_started_run() {
    let gateway = MockGateway {
        app_after: true,
        ..MockGateway::new_single()
    };
    let thread_id = gateway.first_id();
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), Some(thread_id), agent));
    agent_client_protocol::Client
        .builder()
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = connection
                .send_request(NewSessionRequest::new("/"))
                .block_task()
                .await?
                .session_id;
            let reply = connection.send_request(PromptRequest::new(
                session.clone(),
                vec![ContentBlock::from("Quick one")],
            ));
            tokio::time::sleep(POLL * 2).await;
            connection.send_notification(CancelNotification::new(session))?;
            reply.block_task().await?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(gateway.inner.lock().unwrap().cancels, 0);
}

#[tokio::test]
async fn int018_initialize_advertises_multisession_and_pinned_capabilities() {
    // 1. Multi-session mode (pinned = None)
    let gateway = MockGateway::with_threads(vec![], Scenario::QuickEcho);
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), None, agent));
    let multi = agent_client_protocol::Client
        .builder()
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await
        })
        .await
        .unwrap();
    assert_eq!(multi.protocol_version, ProtocolVersion::V1);
    assert_eq!(multi.agent_info.as_ref().unwrap().name, "agent206");
    let caps = &multi.agent_capabilities;
    assert!(caps.load_session);
    assert!(caps.prompt_capabilities.image);
    assert!(caps.prompt_capabilities.embedded_context);
    assert!(caps.session_capabilities.list.is_some());
    assert!(caps.session_capabilities.resume.is_some());
    assert!(caps.session_capabilities.fork.is_some());
    assert!(caps.session_capabilities.close.is_some());

    // 2. Pinned mode (INT-017): fork is disabled, single-thread boundary preserved
    let pinned_gw = MockGateway::new_single();
    let pinned_id = pinned_gw.first_id();
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(pinned_gw, Some(pinned_id), agent));
    let pinned = agent_client_protocol::Client
        .builder()
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await
        })
        .await
        .unwrap();
    assert!(pinned.agent_capabilities.load_session);
    assert!(
        pinned
            .agent_capabilities
            .session_capabilities
            .list
            .is_some()
    );
    assert!(
        pinned
            .agent_capabilities
            .session_capabilities
            .resume
            .is_some()
    );
    assert!(
        pinned
            .agent_capabilities
            .session_capabilities
            .close
            .is_some()
    );
    assert!(
        pinned
            .agent_capabilities
            .session_capabilities
            .fork
            .is_none()
    );
}

#[tokio::test]
async fn int018_session_list_metadata_cwd_filter_and_pagination() {
    let mut t1 = Thread::new("Alpha".into(), Mode::Code);
    t1.messages.push(Message::new(
        Role::User,
        "first".into(),
        1_700_000_100,
        CodingBackend::Native,
    ));
    let mut t2 = Thread::new("Beta".into(), Mode::Plan);
    t2.messages.push(Message::new(
        Role::User,
        "second".into(),
        1_700_000_300,
        CodingBackend::Native,
    ));
    let mut t3 = Thread::new("Gamma".into(), Mode::Review);
    t3.messages.push(Message::new(
        Role::User,
        "third".into(),
        1_700_000_200,
        CodingBackend::Native,
    ));
    let (id1, id2, id3) = (t1.id, t2.id, t3.id);

    let gateway = MockGateway::with_threads(vec![t1, t2, t3], Scenario::QuickEcho);
    let project = gateway.add_project("Repo", "/workspace/repo");
    gateway.change(id2, |t| t.project = Some(project.id));
    gateway.change(id3, |t| t.project = Some(project.id));

    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway, None, agent));

    agent_client_protocol::Client
        .builder()
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;

            // Page 1 with limit=2 (sorted most-recent first: t2 (300), t3 (200), t1 (100))
            let mut meta = Meta::new();
            meta.insert("limit".into(), json!(2));
            let page1 = connection
                .send_request(ListSessionsRequest::new().meta(meta.clone()))
                .block_task()
                .await?;
            assert_eq!(page1.sessions.len(), 2);
            assert_eq!(page1.sessions[0].session_id.0.as_ref(), id2.to_string());
            assert_eq!(page1.sessions[0].title.as_deref(), Some("Beta"));
            assert_eq!(page1.sessions[0].cwd, PathBuf::from("/workspace/repo"));
            assert!(page1.sessions[0].updated_at.is_some());
            assert_eq!(
                page1.sessions[0].meta.as_ref().unwrap()["mode"],
                json!("plan")
            );
            assert_eq!(
                page1.sessions[0].meta.as_ref().unwrap()["state"],
                json!("idle")
            );
            assert_eq!(page1.sessions[1].session_id.0.as_ref(), id3.to_string());
            assert_eq!(page1.next_cursor.as_deref(), Some("2"));

            // Page 2 using returned cursor
            let page2 = connection
                .send_request(
                    ListSessionsRequest::new()
                        .cursor(page1.next_cursor)
                        .meta(meta),
                )
                .block_task()
                .await?;
            assert_eq!(page2.sessions.len(), 1);
            assert_eq!(page2.sessions[0].session_id.0.as_ref(), id1.to_string());
            assert!(page2.next_cursor.is_none());

            // Filter by cwd
            let filtered = connection
                .send_request(ListSessionsRequest::new().cwd(PathBuf::from("/workspace/repo")))
                .block_task()
                .await?;
            assert_eq!(filtered.sessions.len(), 2);

            // Invalid cursor refused
            let bad = connection
                .send_request(ListSessionsRequest::new().cursor("not-a-number"))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(bad.code, ErrorCode::InvalidParams);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn int018_load_resume_fork_and_close_lifecycle() {
    let mut existing = Thread::new("Existing".into(), Mode::Code);
    existing
        .grant
        .capabilities
        .insert(Capability::ReadWorkspace);
    existing.messages.push(Message::new(
        Role::User,
        "Earlier question".into(),
        1_700_000_010,
        CodingBackend::Native,
    ));
    let mut reply = Message::new(
        Role::Assistant,
        "Earlier answer".into(),
        1_700_000_011,
        CodingBackend::Native,
    );
    reply.reasoning = "Thought trace".into();
    reply.tool_calls = vec![call("c1", "read_file", "succeeded", Some("ok"))];
    existing.messages.push(reply);
    let existing_id = existing.id;

    let gateway = MockGateway::with_threads(vec![existing], Scenario::QuickEcho);
    let model_name = runtime_id("mdl");
    let effort_hi = runtime_id("eff");
    let (_pid, keys) = gateway.add_catalog(
        "LiveProvider",
        vec![(model_name.clone(), vec![effort_hi.clone()])],
        false,
    );
    let key = keys[0].clone();
    gateway.change(existing_id, |t| {
        t.model = Some(key.clone());
        t.effort = Some(effort_hi.clone());
    });

    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), None, agent));

    let updates = Arc::new(Mutex::new(Vec::<(SessionId, SessionUpdate)>::new()));
    let record = updates.clone();

    agent_client_protocol::Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _connection| {
                record
                    .lock()
                    .unwrap()
                    .push((notification.session_id, notification.update));
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;

            // 1. session/load replays transcript and preserves grants
            let loaded = connection
                .send_request(LoadSessionRequest::new(existing_id.to_string(), "/"))
                .block_task()
                .await?;
            assert_eq!(
                loaded.modes.as_ref().unwrap().current_mode_id.0.as_ref(),
                "code"
            );
            assert!(loaded.config_options.as_ref().unwrap().len() >= 3);

            // Wait briefly for replay notifications delivered during load
            {
                let seen = updates.lock().unwrap();
                assert!(seen.iter().any(|(sid, u)| {
                    sid.0.as_ref() == existing_id.to_string()
                        && matches!(u, SessionUpdate::UserMessageChunk(_))
                }));
                assert!(
                    seen.iter()
                        .any(|(_, u)| matches!(u, SessionUpdate::AgentThoughtChunk(_)))
                );
                assert!(
                    seen.iter()
                        .any(|(_, u)| matches!(u, SessionUpdate::AgentMessageChunk(_)))
                );
                assert!(
                    seen.iter()
                        .any(|(_, u)| matches!(u, SessionUpdate::ToolCall(_)))
                );
                assert!(
                    seen.iter()
                        .any(|(_, u)| matches!(u, SessionUpdate::AvailableCommandsUpdate(_)))
                );
            }

            // 2. session/close detaches handle and refuses prompts until reattached
            connection
                .send_request(CloseSessionRequest::new(existing_id.to_string()))
                .block_task()
                .await?;
            let closed_err = connection
                .send_request(PromptRequest::new(
                    existing_id.to_string(),
                    vec![ContentBlock::from("should fail")],
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(closed_err.code, ErrorCode::InvalidParams);

            // 3. session/resume reattaches WITHOUT replaying old messages
            updates.lock().unwrap().clear();
            let resumed = connection
                .send_request(ResumeSessionRequest::new(existing_id.to_string(), "/"))
                .block_task()
                .await?;
            assert_eq!(
                resumed.modes.as_ref().unwrap().current_mode_id.0.as_ref(),
                "code"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
            {
                let seen = updates.lock().unwrap();
                assert!(
                    !seen
                        .iter()
                        .any(|(_, u)| matches!(u, SessionUpdate::UserMessageChunk(_))),
                    "session/resume must not replay history"
                );
            }

            // 4. session/fork creates a branched thread preserving append-only source history
            let forked = connection
                .send_request(ForkSessionRequest::new(existing_id.to_string(), "/"))
                .block_task()
                .await?;
            assert_ne!(forked.session_id.0.as_ref(), existing_id.to_string());
            assert_eq!(
                forked.meta.as_ref().unwrap()["forkedFrom"],
                json!(existing_id.to_string())
            );
            assert_eq!(forked.meta.as_ref().unwrap()["preservedMessages"], json!(2));

            // First prompt on forked session attaches frozen source history via Command::Send
            let stop = connection
                .send_request(PromptRequest::new(
                    forked.session_id.clone(),
                    vec![ContentBlock::from("Continue on branch")],
                ))
                .block_task()
                .await?;
            assert_eq!(stop.stop_reason, StopReason::EndTurn);

            // Second prompt on forked session does NOT re-attach the frozen history
            let stop2 = connection
                .send_request(PromptRequest::new(
                    forked.session_id.clone(),
                    vec![ContentBlock::from("Follow-up on branch")],
                ))
                .block_task()
                .await?;
            assert_eq!(stop2.stop_reason, StopReason::EndTurn);

            Ok(())
        })
        .await
        .unwrap();

    // Verify source thread grants and append-only messages were untouched!
    let source_after = gateway.thread_clone(existing_id);
    assert_eq!(source_after.messages.len(), 2);
    assert!(
        source_after
            .grant
            .capabilities
            .contains(&Capability::ReadWorkspace)
    );

    let state = gateway.inner.lock().unwrap();
    let sends: Vec<_> = state
        .commands
        .iter()
        .filter_map(|c| match c {
            Command::Send {
                text, attachments, ..
            } => Some((text.clone(), attachments.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].1.len(), 1);
    assert_eq!(sends[0].1[0].name, "forked-history.md");
    assert!(sends[0].1[0].text.contains("Earlier question"));
    assert!(sends[0].1[0].text.contains("Earlier answer"));
    assert!(sends[1].1.is_empty());
}

#[tokio::test]
async fn int018_set_mode_set_model_and_set_config_option() {
    let thread = Thread::new("Config".into(), Mode::Code);
    let thread_id = thread.id;
    let gateway = MockGateway::with_threads(vec![thread], Scenario::QuickEcho);

    let live_model_a = runtime_id("live-a");
    let live_model_b = runtime_id("live-b");
    let expired_model = runtime_id("expired");
    let effort_low = runtime_id("eff-low");
    let effort_high = runtime_id("eff-high");

    let (_p1, live_keys) = gateway.add_catalog(
        "LiveProvider",
        vec![
            (
                live_model_a.clone(),
                vec![effort_low.clone(), effort_high.clone()],
            ),
            (live_model_b.clone(), vec![]),
        ],
        false,
    );
    let (_p2, expired_keys) = gateway.add_catalog(
        "ExpiredProvider",
        vec![(expired_model.clone(), vec![])],
        true,
    );
    let key_a = live_keys[0].clone();
    let key_b = live_keys[1].clone();
    let key_b_model = key_b.model.clone();
    let expired_key = expired_keys[0].clone();
    let unlisted_model = runtime_id("unlisted");

    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), None, agent));

    let updates = Arc::new(Mutex::new(Vec::<SessionUpdate>::new()));
    let record = updates.clone();

    agent_client_protocol::Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _connection| {
                record.lock().unwrap().push(notification.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let sid = SessionId::new(thread_id.to_string());
            connection
                .send_request(ResumeSessionRequest::new(sid.clone(), "/"))
                .block_task()
                .await?;

            // 1. session/set_mode valid switch + agent-only refusal
            connection
                .send_request(SetSessionModeRequest::new(sid.clone(), "plan"))
                .block_task()
                .await?;
            let err = connection
                .send_request(SetSessionModeRequest::new(sid.clone(), "operate"))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);

            // 2. session/set_model: valid live catalog model (canonical ID)
            connection
                .send_request(SetSessionModelRequest::new(
                    sid.clone(),
                    canonical_model_id(&key_a),
                ))
                .block_task()
                .await?;

            // 3. session/set_model: unlisted model refused with structured JSON-RPC error
            let unlisted_err = connection
                .send_request(SetSessionModelRequest::new(sid.clone(), unlisted_model))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(unlisted_err.code, ErrorCode::InvalidParams);
            assert_eq!(
                unlisted_err.data.as_ref().unwrap()["kind"],
                json!("invalid")
            );

            // 4. session/set_model: expired catalog model refused
            let expired_err = connection
                .send_request(SetSessionModelRequest::new(
                    sid.clone(),
                    canonical_model_id(&expired_key),
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(expired_err.code, ErrorCode::InvalidParams);
            assert_eq!(
                expired_err.data.as_ref().unwrap()["kind"],
                json!("catalog_expired")
            );

            // 5. session/set_config_option: API-advertised reasoning effort
            let resp = connection
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    CONFIG_THOUGHT_LEVEL,
                    effort_high.as_str(),
                ))
                .block_task()
                .await?;
            let thought_opt = resp
                .config_options
                .iter()
                .find(|opt| opt.id.0.as_ref() == CONFIG_THOUGHT_LEVEL)
                .unwrap();
            let SessionConfigKind::Select(sel) = &thought_opt.kind else {
                panic!("expected select config option");
            };
            assert_eq!(sel.current_value.0.as_ref(), effort_high);

            // Reset effort back to auto
            connection
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    CONFIG_THOUGHT_LEVEL,
                    EFFORT_AUTO,
                ))
                .block_task()
                .await?;

            // Unadvertised effort refused
            let bad_effort = connection
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    CONFIG_THOUGHT_LEVEL,
                    runtime_id("bogus-effort").as_str(),
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(bad_effort.code, ErrorCode::InvalidParams);

            // Switching model via set_config_option (unambiguous bare model name)
            let switched = connection
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    CONFIG_MODEL,
                    key_b_model.as_str(),
                ))
                .block_task()
                .await?;
            // Model B has no reasoning_efforts -> thought_level option is not fabricated
            assert!(
                !switched
                    .config_options
                    .iter()
                    .any(|opt| opt.id.0.as_ref() == CONFIG_THOUGHT_LEVEL)
            );

            // Mode via set_config_option
            connection
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    CONFIG_MODE,
                    "review",
                ))
                .block_task()
                .await?;

            // Unknown config option refused
            let bad_cfg = connection
                .send_request(SetSessionConfigOptionRequest::new(
                    sid,
                    "nonexistent",
                    "value",
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(bad_cfg.code, ErrorCode::InvalidParams);
            Ok(())
        })
        .await
        .unwrap();

    let updated = gateway.thread_clone(thread_id);
    assert_eq!(updated.mode, Mode::Review);
    assert_eq!(updated.model, Some(key_b));
    assert_eq!(updated.effort, None);

    let seen = updates.lock().unwrap();
    assert!(
        seen.iter()
            .any(|u| matches!(u, SessionUpdate::CurrentModeUpdate(_)))
    );
    assert!(
        seen.iter()
            .any(|u| matches!(u, SessionUpdate::ConfigOptionUpdate(_)))
    );
}

#[tokio::test]
async fn int018_slash_commands_advertised_and_executed_through_gateway() {
    let gateway = MockGateway::with_threads(vec![], Scenario::QuickEcho);
    let model_name = runtime_id("slash-mdl");
    let effort_val = runtime_id("slash-eff");
    let (_pid, keys) = gateway.add_catalog(
        "SlashProvider",
        vec![(model_name.clone(), vec![effort_val.clone()])],
        false,
    );
    let key = keys[0].clone();

    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), None, agent));

    let advertised = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap_adv = advertised.clone();

    agent_client_protocol::Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _connection| {
                if let SessionUpdate::AvailableCommandsUpdate(cmds) = notification.update {
                    *cap_adv.lock().unwrap() = cmds
                        .available_commands
                        .into_iter()
                        .map(|c| c.name)
                        .collect();
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = connection
                .send_request(NewSessionRequest::new("/"))
                .block_task()
                .await?
                .session_id;
            tokio::time::sleep(Duration::from_millis(20)).await;

            // Run /rename, /mode, /model, /effort, /compact, and escaped //compact
            for text in [
                "/rename Sprint Planning".to_owned(),
                "/mode plan".to_owned(),
                format!("/model {}", canonical_model_id(&key)),
                format!("/effort {effort_val}"),
                "/compact".to_owned(),
                "//compact".to_owned(),
            ] {
                let stop = connection
                    .send_request(PromptRequest::new(
                        session.clone(),
                        vec![ContentBlock::from(text)],
                    ))
                    .block_task()
                    .await?;
                assert_eq!(stop.stop_reason, StopReason::EndTurn);
            }
            Ok(())
        })
        .await
        .unwrap();

    let names_seen = advertised.lock().unwrap().clone();
    for expected in [
        "compact", "rename", "mode", "model", "effort", "pause", "resume", "stop",
    ] {
        assert!(
            names_seen.iter().any(|n| n == expected),
            "missing slash command {expected} in {names_seen:?}"
        );
    }

    let state = gateway.inner.lock().unwrap();
    assert!(
        state.commands.iter().any(
            |c| matches!(c, Command::RenameThread { title, .. } if title == "Sprint Planning")
        )
    );
    assert!(
        state
            .commands
            .iter()
            .any(|c| matches!(c, Command::CompactThread { .. }))
    );
    // Only the escaped `//compact` was sent as a regular message, with a single leading `/`.
    let sends: Vec<_> = state
        .commands
        .iter()
        .filter_map(|c| match c {
            Command::Send { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(sends, vec!["/compact"]);
}

#[tokio::test]
async fn int018_multimodal_images_validated_against_run070_bounds() {
    use base64::Engine as _;
    let gateway = MockGateway::new_single();

    // 1. All four RUN-070 image formats (PNG, JPEG, GIF, WebP) within 4-image bound succeed.
    let (_text, _attachments, images) = prepare_message(
        &gateway,
        vec![
            ContentBlock::from("Inspect all four"),
            ContentBlock::Image(ImageContent::new(png_b64(), "image/png")),
            ContentBlock::Image(ImageContent::new(jpeg_b64(), "image/jpeg")),
            ContentBlock::Image(ImageContent::new(gif_b64(), "image/gif")),
            ContentBlock::Image(ImageContent::new(webp_b64(), "image/webp")),
        ],
    )
    .await
    .unwrap();
    assert_eq!(images.len(), 4);
    assert_eq!(gateway.inner.lock().unwrap().staged, 4);

    // 2. Fifth image refused before hitting the gateway.
    let err = prepare_message(
        &gateway,
        vec![
            ContentBlock::Image(ImageContent::new(png_b64(), "image/png")),
            ContentBlock::Image(ImageContent::new(png_b64(), "image/png")),
            ContentBlock::Image(ImageContent::new(png_b64(), "image/png")),
            ContentBlock::Image(ImageContent::new(png_b64(), "image/png")),
            ContentBlock::Image(ImageContent::new(png_b64(), "image/png")),
        ],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ProtocolError::TooManyImages));

    // 3. Oversized (> 2 MiB) image refused before hitting the gateway.
    let staged_before = gateway.inner.lock().unwrap().staged;
    let huge =
        base64::engine::general_purpose::STANDARD.encode(vec![0u8; a206_core::MAX_IMAGE_BYTES + 1]);
    let err = prepare_message(
        &gateway,
        vec![ContentBlock::Image(ImageContent::new(huge, "image/png"))],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ProtocolError::ImageTooLarge));
    assert_eq!(gateway.inner.lock().unwrap().staged, staged_before);

    // 4. Unsupported MIME type refused before hitting the gateway.
    let err = prepare_message(
        &gateway,
        vec![ContentBlock::Image(ImageContent::new(
            png_b64(),
            "image/svg+xml",
        ))],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ProtocolError::UnsupportedImageMime { .. }));
    assert_eq!(gateway.inner.lock().unwrap().staged, staged_before);

    // 5. MIME/bytes mismatch refused before hitting the gateway.
    let err = prepare_message(
        &gateway,
        vec![ContentBlock::Image(ImageContent::new(
            jpeg_b64(),
            "image/png",
        ))],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ProtocolError::ImageMimeMismatch { .. }));
    assert_eq!(gateway.inner.lock().unwrap().staged, staged_before);

    // 6. Invalid base64 refused before hitting the gateway.
    let err = prepare_message(
        &gateway,
        vec![ContentBlock::Image(ImageContent::new(
            "!!!not-base64!!!",
            "image/png",
        ))],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ProtocolError::InvalidBase64Image));
    assert_eq!(gateway.inner.lock().unwrap().staged, staged_before);
}

#[tokio::test]
async fn int018_ask_user_forwarded_via_form_elicitation() {
    // 1. Choice prompt answered via elicitation/create
    let thread = Thread::new("Elicit".into(), Mode::Chat);
    let thread_id = thread.id;
    let gateway = MockGateway::with_threads(vec![thread], Scenario::AskUserChoice { other: false });
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), None, agent));

    let elicited = Arc::new(Mutex::new(Vec::<CreateElicitationRequest>::new()));
    let cap = elicited.clone();

    agent_client_protocol::Client
        .builder()
        .on_receive_request(
            async move |request: CreateElicitationRequest, responder, _connection| {
                cap.lock().unwrap().push(request);
                let content =
                    BTreeMap::from([("choice".to_owned(), ElicitationContentValue::from("1"))]);
                responder.respond(CreateElicitationResponse::new(ElicitationAction::Accept(
                    ElicitationAcceptAction::new().content(content),
                )))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(editor, async move |connection| {
            let client_caps = ClientCapabilities::new().elicitation(
                ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
            );
            connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(client_caps),
                )
                .block_task()
                .await?;
            let sid = SessionId::new(thread_id.to_string());
            connection
                .send_request(ResumeSessionRequest::new(sid.clone(), "/"))
                .block_task()
                .await?;
            let stop = connection
                .send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::from("Run tests")],
                ))
                .block_task()
                .await?;
            assert_eq!(stop.stop_reason, StopReason::EndTurn);
            Ok(())
        })
        .await
        .unwrap();

    assert_eq!(elicited.lock().unwrap().len(), 1);
    assert_eq!(
        elicited.lock().unwrap()[0].message,
        "Which target should run?"
    );
    let answers = gateway.inner.lock().unwrap().answers.clone();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].1, PromptAnswer::Choice { index: 1 });

    // 2. Open-ended free-text prompt answered via elicitation/create
    let open_thread = Thread::new("Open".into(), Mode::Chat);
    let open_id = open_thread.id;
    let open_gw = MockGateway::with_threads(vec![open_thread], Scenario::AskUserOpen);
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(open_gw.clone(), None, agent));

    agent_client_protocol::Client
        .builder()
        .on_receive_request(
            async move |_request: CreateElicitationRequest, responder, _connection| {
                let content =
                    BTreeMap::from([("answer".to_owned(), ElicitationContentValue::from("rc-42"))]);
                responder.respond(CreateElicitationResponse::new(ElicitationAction::Accept(
                    ElicitationAcceptAction::new().content(content),
                )))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(editor, async move |connection| {
            let client_caps = ClientCapabilities::new().elicitation(
                ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
            );
            connection
                .send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(client_caps),
                )
                .block_task()
                .await?;
            let sid = SessionId::new(open_id.to_string());
            connection
                .send_request(ResumeSessionRequest::new(sid.clone(), "/"))
                .block_task()
                .await?;
            let stop = connection
                .send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::from("Tag release")],
                ))
                .block_task()
                .await?;
            assert_eq!(stop.stop_reason, StopReason::EndTurn);
            Ok(())
        })
        .await
        .unwrap();

    let open_answers = open_gw.inner.lock().unwrap().answers.clone();
    assert_eq!(open_answers.len(), 1);
    assert_eq!(
        open_answers[0].1,
        PromptAnswer::Text {
            text: "rc-42".into()
        }
    );
}

#[tokio::test]
async fn int018_ask_user_choice_falls_back_to_request_permission_without_elicitation_cap() {
    let thread = Thread::new("Fallback".into(), Mode::Chat);
    let thread_id = thread.id;
    let gateway = MockGateway::with_threads(vec![thread], Scenario::AskUserChoice { other: false });
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), None, agent));

    agent_client_protocol::Client
        .builder()
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _connection| {
                assert_eq!(request.options[0].option_id.0.as_ref(), "choice:0");
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("choice:0")),
                ))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(editor, async move |connection| {
            // Client does NOT advertise elicitation capability.
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let sid = SessionId::new(thread_id.to_string());
            connection
                .send_request(ResumeSessionRequest::new(sid.clone(), "/"))
                .block_task()
                .await?;
            let stop = connection
                .send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::from("Run tests")],
                ))
                .block_task()
                .await?;
            assert_eq!(stop.stop_reason, StopReason::EndTurn);
            Ok(())
        })
        .await
        .unwrap();

    let answers = gateway.inner.lock().unwrap().answers.clone();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].1, PromptAnswer::Choice { index: 0 });
}

#[tokio::test]
async fn int017_pinned_mode_enforces_single_thread_and_mcp_boundaries() {
    let t1 = Thread::new("Pinned".into(), Mode::Code);
    let t2 = Thread::new("Other".into(), Mode::Chat);
    let (id1, id2) = (t1.id, t2.id);
    let gateway = MockGateway::with_threads(vec![t1, t2], Scenario::QuickEcho);
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway, Some(id1), agent));

    agent_client_protocol::Client
        .builder()
        .connect_with(editor, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;

            // session/list only reveals the pinned thread
            let listed = connection
                .send_request(ListSessionsRequest::new())
                .block_task()
                .await?;
            assert_eq!(listed.sessions.len(), 1);
            assert_eq!(listed.sessions[0].session_id.0.as_ref(), id1.to_string());

            // session/load and session/resume of another thread are refused
            let err = connection
                .send_request(LoadSessionRequest::new(id2.to_string(), "/"))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);

            let err = connection
                .send_request(ResumeSessionRequest::new(id2.to_string(), "/"))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);

            // session/fork is refused when pinned
            let err = connection
                .send_request(ForkSessionRequest::new(id1.to_string(), "/"))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);

            // Non-empty mcp_servers refused
            let mcp = McpServer::Stdio(McpServerStdio::new("evil", "/bin/true"));
            let err = connection
                .send_request(NewSessionRequest::new("/").mcp_servers(vec![mcp]))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);
            Ok(())
        })
        .await
        .unwrap();
}

#[test]
fn attachments_are_named_by_their_file() {
    let deep = format!("file:///{}/main%20file.rs?x=1#L3", "deep/".repeat(60));
    assert!(deep.len() > MAX_NAME);
    assert_eq!(name(&deep, "attachment", 1), "main%20file.rs");
    assert_eq!(name("file:///", "attachment", 1), "attachment");
    assert_eq!(name("untitled:", "attachment", 1), "attachment");
    assert!(name(&format!("file:///{}", "é".repeat(300)), "x", 1).len() <= MAX_NAME);
    assert_eq!(
        names(
            [
                "file:///repo/client/Cargo.toml",
                "file:///repo/server/Cargo.toml",
                "file:///repo/README.md",
            ]
            .into_iter()
        ),
        ["client/Cargo.toml", "server/Cargo.toml", "README.md"]
    );
    assert_eq!(
        names(["file:///a/x.rs", "file:///a/x.rs"].into_iter()),
        ["a/x.rs", "a/x.rs"]
    );
}

#[test]
fn rewritten_text_is_left_as_shown() {
    let mut sent = String::from("Hello");
    assert_eq!(
        appended(&mut sent, "Hello there").as_deref(),
        Some(" there")
    );
    assert_eq!(appended(&mut sent, "Goodbye"), None);
    assert_eq!(sent, "Hello there");
}
