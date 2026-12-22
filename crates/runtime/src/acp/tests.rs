//! Deterministic unit and mock-JSON-RPC tests for `agent206 acp` (`INT-017`, `INT-018`).
//!
//! All model IDs, provider IDs, effort levels and session IDs are generated at
//! runtime (zero hardcoded model names or catalogs).
use super::protocol::{
    CONFIG_MODE, CONFIG_MODEL, CONFIG_THOUGHT_LEVEL, EFFORT_AUTO, MAX_NAME, ProtocolError,
    SetSessionModelRequest, canonical_model_id, name, names, prepare_message,
};
use super::session::{MAX_CONCURRENT_PROMPTS, POLL, appended};
use super::*;
use a206_core::{
    ApprovalDecision, ApprovalRequest, Capability, Catalog, CodingBackend, ErrorKind, ErrorReport,
    Event, EventKind, Ignore, ImageAttachment, Message, Mode, ModelInfo, ModelKey, Project,
    PromptAnswer, ProviderApi, ProviderConfig, Role, RunState, Settings, Snapshot, TextAttachment,
    Thread, ToolPermission, UserPrompt,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
    images: HashMap<String, Vec<u8>>,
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
                images: HashMap::new(),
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
            Command::ForkThread {
                source,
                title,
                mode,
                cwd,
                ..
            } => {
                let Some(title) = title else {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::InvalidRequest,
                        "ACP forks name a title",
                    )));
                };
                let mut state = self.inner.lock().unwrap();
                let Some(src) = state.threads.iter().find(|t| t.id == source).cloned() else {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "thread not found",
                    )));
                };
                let mode = mode.unwrap_or(src.mode);
                if mode != src.mode && mode.agent_only() {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::InvalidRequest,
                        "agent-only mode",
                    )));
                }
                let mut thread = Thread::new(title, mode);
                thread.agent = src.agent;
                thread.works_as = src.works_as;
                thread.acp_cwd = cwd;
                thread.messages = src.messages;
                if src.backend != CodingBackend::Acp {
                    let now = crate::provider::now();
                    if let Some(model) = src.model
                        && state
                            .catalogs
                            .iter()
                            .any(|c| !c.stale(now) && c.models.iter().any(|m| m.key == model))
                    {
                        thread.model = Some(model);
                        thread.effort = src.effort;
                    }
                }
                state.threads.push(thread.clone());
                Some(Reply::Thread(Box::new(thread)))
            }
            Command::SetAcpCwd { thread: id, cwd } => {
                let mut state = self.inner.lock().unwrap();
                let Some(thread) = state.threads.iter_mut().find(|t| t.id == id) else {
                    return Some(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "thread not found",
                    )));
                };
                thread.acp_cwd = cwd;
                Some(Reply::Ok)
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
            Command::CompactThread { thread: id } | Command::CompactThreadAs { thread: id, .. } => {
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
                let digest = runtime_id("img");
                let size = data.len() as u64;
                state.images.insert(digest.clone(), data);
                Some(Reply::Image(ImageAttachment {
                    name,
                    media_type,
                    digest,
                    size,
                }))
            }
            Command::ReadImage { digest } => {
                let state = self.inner.lock().unwrap();
                match state.images.get(&digest) {
                    Some(bytes) => Some(Reply::ImageData(bytes.clone())),
                    None => Some(Reply::Error(ErrorReport::new(
                        ErrorKind::NotFound,
                        "image not found",
                    ))),
                }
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
async fn cancelling_after_a_successful_pause_still_stops_the_paused_prompt() {
    let gateway = MockGateway {
        until_cancelled: true,
        ..MockGateway::new_single()
    };
    let thread_id = gateway.first_id();
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), Some(thread_id), agent));
    let (stop, pause_stop) = agent_client_protocol::Client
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
            // The editor sends /pause as a prompt of its own; it completes
            // without ending the running prompt.
            let pause_stop = connection
                .send_request(PromptRequest::new(
                    session.clone(),
                    vec![ContentBlock::from("/pause")],
                ))
                .block_task()
                .await?
                .stop_reason;
            connection.send_notification(CancelNotification::new(session))?;
            let stop = tokio::time::timeout(POLL * 40, reply.block_task())
                .await
                .expect("the paused prompt must observe the editor's cancel")?
                .stop_reason;
            Ok((stop, pause_stop))
        })
        .await
        .unwrap();
    assert_eq!(pause_stop, StopReason::EndTurn);
    assert_eq!(stop, StopReason::Cancelled);
    let state = gateway.inner.lock().unwrap();
    assert!(
        state
            .commands
            .iter()
            .any(|c| matches!(c, Command::PauseRun { .. }))
    );
    assert_eq!(state.cancels, 1);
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

            // 4. session/fork creates a branched thread preserving append-only source history on the gateway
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

            // First prompt on forked session does NOT consume user attachment slots
            let stop = connection
                .send_request(PromptRequest::new(
                    forked.session_id.clone(),
                    vec![ContentBlock::from("Continue on branch")],
                ))
                .block_task()
                .await?;
            assert_eq!(stop.stop_reason, StopReason::EndTurn);

            // Second prompt on forked session continues cleanly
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
    let forked_thread = state
        .threads
        .iter()
        .find(|t| t.id != existing_id && t.title.ends_with("(fork)"))
        .expect("forked thread persisted on gateway");
    assert!(
        forked_thread
            .messages
            .iter()
            .any(|m| m.text == "Earlier question")
    );
    assert!(
        forked_thread
            .messages
            .iter()
            .any(|m| m.text == "Earlier answer")
    );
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
    assert!(sends[0].1.is_empty());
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
            .any(|c| matches!(c, Command::CompactThreadAs { .. }))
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

// ── Real gateway + real `serve_connection` transport regression harness ──────

/// A `Gateway` client speaking real MessagePack frames over `tokio::io::duplex`
/// to `crate::gateway::serve_connection` (exercising its `CONNECTION_CONCURRENCY`
/// semaphore and real gateway persistence).
#[derive(Clone)]
struct DuplexGateway {
    sender: tokio::sync::mpsc::Sender<(
        a206_protocol::Request<Command>,
        tokio::sync::oneshot::Sender<Option<Reply>>,
    )>,
}

impl DuplexGateway {
    fn connect(gateway: crate::gateway::Gateway) -> Self {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        // Detached: lives for the duration of the test's duplex connection.
        tokio::spawn(async move {
            (crate::gateway::serve_connection(gateway, server_read, server_write).await).ignore();
        });

        let (mut client_read, mut client_write) = tokio::io::split(client_io);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(
            a206_protocol::Request<Command>,
            tokio::sync::oneshot::Sender<Option<Reply>>,
        )>(64);
        let pending: Arc<
            tokio::sync::Mutex<HashMap<uuid::Uuid, tokio::sync::oneshot::Sender<Option<Reply>>>>,
        > = Arc::default();
        let reads = Arc::clone(&pending);
        tokio::spawn(async move {
            while let Ok(Some(response)) =
                crate::transport::read_frame::<a206_protocol::Response<Reply>>(&mut client_read)
                    .await
            {
                if let Some(waiter) = reads.lock().await.remove(&response.id) {
                    (waiter.send(Some(response.body))).ignore();
                }
            }
            for (_, waiter) in reads.lock().await.drain() {
                (waiter.send(None)).ignore();
            }
        });
        tokio::spawn(async move {
            while let Some((req, waiter)) = rx.recv().await {
                pending.lock().await.insert(req.id, waiter);
                if crate::transport::write_frame(&mut client_write, &req)
                    .await
                    .is_err()
                {
                    if let Some(waiter) = pending.lock().await.remove(&req.id) {
                        (waiter.send(None)).ignore();
                    }
                    break;
                }
            }
        });
        Self { sender: tx }
    }
}

impl Gateway for DuplexGateway {
    async fn call(&self, body: Command) -> Option<Reply> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let req = a206_protocol::Request {
            id: uuid::Uuid::new_v4(),
            body,
        };
        self.sender.send((req, tx)).await.ok()?;
        rx.await.ok().flatten()
    }
}

struct OpenedProviderRequest {
    body: serde_json::Value,
    feed: tokio::sync::mpsc::Sender<Vec<u8>>,
}

impl OpenedProviderRequest {
    async fn respond_text(self, text: &str) {
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"index": 0, "delta": {"content": text}}]}),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        );
        (self.feed.send(sse.into_bytes()).await).ignore();
    }

    async fn respond_ask_user(self, call_id: &str, question: &str) {
        let args = json!({
            "question": question,
            "choices": ["yes", "no"],
            "allow_other": false,
        })
        .to_string();
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"index": 0, "delta": {"role": "assistant"}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": call_id, "type": "function", "function": {"name": "ask_user", "arguments": args}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        );
        (self.feed.send(sse.into_bytes()).await).ignore();
    }
}

/// Start a local loopback OpenAI-compatible mock server, register its provider
/// and live catalog in `gateway`, and return `(model_key, incoming_requests)`.
async fn start_mock_provider(
    gateway: &crate::gateway::Gateway,
) -> (ModelKey, tokio::sync::mpsc::Receiver<OpenedProviderRequest>) {
    use axum::response::IntoResponse;

    #[derive(Clone)]
    struct MockApi {
        opened: tokio::sync::mpsc::Sender<OpenedProviderRequest>,
        catalog: serde_json::Value,
    }

    async fn handle(
        axum::extract::State(api): axum::extract::State<MockApi>,
        method: axum::http::Method,
        body: axum::body::Bytes,
    ) -> axum::response::Response {
        if method == axum::http::Method::GET {
            return axum::Json(api.catalog).into_response();
        }
        let (feed, pieces) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        (api.opened
            .send(OpenedProviderRequest { body: parsed, feed })
            .await)
            .ignore();
        let stream = futures_util::stream::unfold(pieces, |mut pieces| async move {
            let piece = pieces.recv().await?;
            Some((Ok::<Vec<u8>, std::io::Error>(piece), pieces))
        });
        (
            [("content-type", "text/event-stream")],
            axum::body::Body::from_stream(stream),
        )
            .into_response()
    }

    let model_name = runtime_id("model");
    let catalog = json!({
        "data": [{ "id": model_name, "context_length": 64_000 }]
    });
    let (opened_tx, opened_rx) = tokio::sync::mpsc::channel(32);
    let router = axum::Router::new().fallback(handle).with_state(MockApi {
        opened: opened_tx,
        catalog,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        (axum::serve(listener, router).await).ignore();
    });

    let provider_id = Id::new_v4();
    let mut settings = gateway.snapshot().unwrap().settings;
    settings.providers.push(ProviderConfig {
        id: provider_id,
        label: runtime_id("mock-provider"),
        base_url: format!("http://{addr}/v1"),
        credential: None,
        api: ProviderApi::OpenAi,
        shared: false,
    });
    let req = |body: Command| a206_protocol::Request {
        id: uuid::Uuid::new_v4(),
        body,
    };
    let saved = gateway
        .request(req(Command::SaveSettings(Box::new(settings))))
        .await;
    assert!(matches!(saved.body, Reply::Ok), "{saved:?}");
    let refreshed = gateway
        .request(req(Command::RefreshCatalog {
            provider: provider_id,
        }))
        .await;
    assert!(matches!(refreshed.body, Reply::Catalog(_)), "{refreshed:?}");

    (
        ModelKey {
            provider: provider_id,
            model: model_name,
        },
        opened_rx,
    )
}

#[tokio::test]
async fn finding1_fork_history_survives_close_and_acp_restart_before_first_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let real_gw = crate::gateway::Gateway::open(dir.path()).unwrap();
    let (model, mut provider_rx) = start_mock_provider(&real_gw).await;
    let duplex = DuplexGateway::connect(real_gw.clone());

    // Create a source conversation and record one real user + assistant turn.
    let Reply::Thread(source) = duplex
        .call(Command::CreateThread {
            title: "Deployment".into(),
            mode: Mode::Chat,
        })
        .await
        .unwrap()
    else {
        panic!("expected Thread");
    };
    let source_id = source.id;
    let Reply::Thread(_) = duplex
        .call(Command::ConfigureThread {
            id: source_id,
            mode: Mode::Chat,
            model: Some(model),
            subagent_models: BTreeSet::new(),
        })
        .await
        .unwrap()
    else {
        panic!("expected configured Thread");
    };
    let send_task = {
        let gw = duplex.clone();
        tokio::spawn(async move {
            gw.call(Command::Send {
                thread: source_id,
                text: "Deploy cluster blue-green".into(),
                attachments: Vec::new(),
                images: Vec::new(),
            })
            .await
        })
    };
    let req = provider_rx.recv().await.unwrap();
    req.respond_text("Blue-green checklist ready.").await;
    assert!(matches!(send_task.await.unwrap(), Some(Reply::Thread(_))));

    // Connection 1: fork the source session, then immediately close it BEFORE any prompt.
    let (server_1, client_1) = agent_client_protocol::Channel::duplex();
    let gw_1 = duplex.clone();
    let srv_1 = tokio::spawn(async move { serve_on(gw_1, None, server_1).await });
    let forked_session_id: SessionId = agent_client_protocol::Client
        .builder()
        .connect_with(client_1, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let forked = connection
                .send_request(ForkSessionRequest::new(source_id.to_string(), "/deploy"))
                .block_task()
                .await?;
            assert_eq!(forked.meta.as_ref().unwrap()["preservedMessages"], json!(2));
            connection
                .send_request(CloseSessionRequest::new(forked.session_id.clone()))
                .block_task()
                .await?;
            Ok(forked.session_id)
        })
        .await
        .unwrap();
    srv_1.await.unwrap().unwrap();

    // Connection 2 (fresh ServerState simulating ACP process restart):
    // load the closed fork and verify its full inherited history is replayed!
    let replayed: Arc<Mutex<Vec<SessionUpdate>>> = Arc::default();
    let replayed_ref = Arc::clone(&replayed);
    let (server_2, client_2) = agent_client_protocol::Channel::duplex();
    let gw_2 = duplex.clone();
    let srv_2 = tokio::spawn(async move { serve_on(gw_2, None, server_2).await });
    let sid_for_load = forked_session_id.clone();
    agent_client_protocol::Client
        .builder()
        .on_receive_notification(
            async move |note: SessionNotification, _cx| {
                replayed_ref.lock().unwrap().push(note.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client_2, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            connection
                .send_request(LoadSessionRequest::new(sid_for_load.clone(), "/deploy"))
                .block_task()
                .await?;
            // Also verify closing and resuming still retains gateway-stored history.
            connection
                .send_request(CloseSessionRequest::new(sid_for_load.clone()))
                .block_task()
                .await?;
            connection
                .send_request(ResumeSessionRequest::new(sid_for_load, "/deploy"))
                .block_task()
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    srv_2.await.unwrap().unwrap();

    let seen = replayed.lock().unwrap();
    let user_replayed: Vec<String> = seen
        .iter()
        .filter_map(|u| match u {
            SessionUpdate::UserMessageChunk(chunk) => match &chunk.content {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let agent_replayed = text_updates(&seen, false);
    assert_eq!(user_replayed, vec!["Deploy cluster blue-green"]);
    assert_eq!(agent_replayed, "Blue-green checklist ready.");

    // Source thread stayed untouched and fork has its own persisted messages.
    let snap = real_gw.snapshot().unwrap();
    let fork_id = Id::parse_str(forked_session_id.0.as_ref()).unwrap();
    assert_eq!(snap.thread(source_id).unwrap().messages.len(), 2);
    assert_eq!(snap.thread(fork_id).unwrap().messages.len(), 2);
    assert_ne!(source_id, fork_id);
    let texts = |id: Id| -> Vec<String> {
        snap.thread(id)
            .unwrap()
            .messages
            .iter()
            .map(|m| m.text.clone())
            .collect()
    };
    assert_eq!(texts(source_id), texts(fork_id));
}

#[tokio::test]
async fn finding2_fork_first_prompt_keeps_history_across_rejection_cancel_and_eight_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let real_gw = crate::gateway::Gateway::open(dir.path()).unwrap();
    let (model, mut provider_rx) = start_mock_provider(&real_gw).await;
    let duplex = DuplexGateway::connect(real_gw.clone());

    let Reply::Thread(source) = duplex
        .call(Command::CreateThread {
            title: "Original".into(),
            mode: Mode::Chat,
        })
        .await
        .unwrap()
    else {
        panic!("expected Thread");
    };
    let source_id = source.id;
    duplex
        .call(Command::ConfigureThread {
            id: source_id,
            mode: Mode::Chat,
            model: Some(model),
            subagent_models: BTreeSet::new(),
        })
        .await
        .unwrap();
    let seed_task = {
        let gw = duplex.clone();
        tokio::spawn(async move {
            gw.call(Command::Send {
                thread: source_id,
                text: "Inherited deployment context token alpha-99".into(),
                attachments: Vec::new(),
                images: Vec::new(),
            })
            .await
        })
    };
    provider_rx
        .recv()
        .await
        .unwrap()
        .respond_text("Noted alpha-99.")
        .await;
    assert!(matches!(seed_task.await.unwrap(), Some(Reply::Thread(_))));

    // Responder for the single accepted prompt (after rejected 9-attachment attempt).
    let captured_body: Arc<Mutex<Option<serde_json::Value>>> = Arc::default();
    let captured_ref = Arc::clone(&captured_body);
    let provider_task = tokio::spawn(async move {
        let req = provider_rx.recv().await.unwrap();
        *captured_ref.lock().unwrap() = Some(req.body.clone());
        req.respond_text("Fork accepted all eight documents.").await;
    });

    let (server, client) = agent_client_protocol::Channel::duplex();
    let gw = duplex.clone();
    tokio::spawn(async move {
        (serve_on(gw, None, server).await).ignore();
    });

    agent_client_protocol::Client
        .builder()
        .connect_with(client, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let forked = connection
                .send_request(ForkSessionRequest::new(source_id.to_string(), "/"))
                .block_task()
                .await?;

            let make_docs = |count: usize| -> Vec<ContentBlock> {
                let mut blocks = vec![ContentBlock::from("Review these files")];
                for i in 0..count {
                    blocks.push(ContentBlock::Resource(EmbeddedResource::new(
                        EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(
                            format!("doc body {i}"),
                            format!("file:///repo/doc-{i}.txt"),
                        )),
                    )));
                }
                blocks
            };

            // 1. Sending 9 user attachments is rejected by the gateway's 8-attachment limit.
            let rejected = connection
                .send_request(PromptRequest::new(forked.session_id.clone(), make_docs(9)))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(rejected.code, ErrorCode::InvalidParams);

            // 2. Retrying with 8 user attachments (full gateway limit) succeeds AND keeps fork history!
            let accepted = connection
                .send_request(PromptRequest::new(forked.session_id.clone(), make_docs(8)))
                .block_task()
                .await?;
            assert_eq!(accepted.stop_reason, StopReason::EndTurn);
            Ok(())
        })
        .await
        .unwrap();

    provider_task.await.unwrap();
    let body = captured_body
        .lock()
        .unwrap()
        .clone()
        .expect("provider received retried prompt");
    let serialized = body.to_string();
    assert!(
        serialized.contains("Inherited deployment context token alpha-99"),
        "inherited fork history must reach model after rejected first attempt: {serialized}"
    );
    assert!(serialized.contains("Noted alpha-99."));
    for i in 0..8 {
        assert!(
            serialized.contains(&format!("doc body {i}")),
            "missing user attachment {i} in model request"
        );
    }
}

#[tokio::test]
async fn finding3_concurrent_prompts_do_not_deadlock_answers_or_cancel_over_real_transport() {
    let dir = tempfile::tempdir().unwrap();
    let real_gw = crate::gateway::Gateway::open(dir.path()).unwrap();
    let (model, mut provider_rx) = start_mock_provider(&real_gw).await;
    let duplex = DuplexGateway::connect(real_gw.clone());

    // Create MAX_CONCURRENT_PROMPTS + 1 conversations with `ask_user` allowed.
    let mut thread_ids = Vec::new();
    for i in 0..=MAX_CONCURRENT_PROMPTS {
        let Reply::Thread(thread) = duplex
            .call(Command::CreateThread {
                title: format!("Concurrent {i}"),
                mode: Mode::Chat,
            })
            .await
            .unwrap()
        else {
            panic!("expected Thread");
        };
        duplex
            .call(Command::ConfigureThread {
                id: thread.id,
                mode: Mode::Chat,
                model: Some(model.clone()),
                subagent_models: BTreeSet::new(),
            })
            .await
            .unwrap();
        duplex
            .call(Command::SetToolPermission {
                thread: thread.id,
                tool: "ask_user".into(),
                permission: Some(ToolPermission::Allow),
            })
            .await
            .unwrap();
        thread_ids.push(thread.id);
    }

    // Provider responds to each first turn with an `ask_user` tool call and to
    // any follow-up turn (after answer) with a plain text completion.
    let provider_task = tokio::spawn(async move {
        let mut idx = 0usize;
        while let Some(req) = provider_rx.recv().await {
            let has_tool_result = req.body["messages"]
                .as_array()
                .is_some_and(|msgs| msgs.iter().any(|m| m["role"] == "tool"));
            if has_tool_result {
                req.respond_text("Answered cleanly.").await;
            } else {
                idx += 1;
                req.respond_ask_user(&format!("ask-{idx}"), &format!("Confirm batch {idx}?"))
                    .await;
            }
        }
    });

    // Gate elicitation answers so ALL MAX_CONCURRENT_PROMPTS prompts stay
    // blocked inside `serve_connection` at the same time before we test the
    // overflow rejection, cancellations, and answers!
    let arrived_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let all_arrived = Arc::new(tokio::sync::Notify::new());
    let release_answers = Arc::new(tokio::sync::Semaphore::new(0));

    let arrived_ref = Arc::clone(&arrived_count);
    let all_arrived_ref = Arc::clone(&all_arrived);
    let release_ref = Arc::clone(&release_answers);

    let (server, client) = agent_client_protocol::Channel::duplex();
    let gw = duplex.clone();
    tokio::spawn(async move {
        (serve_on(gw, None, server).await).ignore();
    });

    let tids = thread_ids.clone();
    tokio::time::timeout(
        Duration::from_secs(15),
        agent_client_protocol::Client
            .builder()
            .on_receive_request(
                async move |_req: CreateElicitationRequest, responder, connection| {
                    let count = arrived_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    if count == MAX_CONCURRENT_PROMPTS {
                        all_arrived_ref.notify_one();
                    }
                    let gate = Arc::clone(&release_ref);
                    connection.spawn(async move {
                        gate.acquire().await.expect("semaphore open").forget();
                        let mut content = BTreeMap::new();
                        content.insert(
                            "choice".to_owned(),
                            ElicitationContentValue::String("0".into()),
                        );
                        responder.respond(CreateElicitationResponse::new(
                            ElicitationAction::Accept(
                                ElicitationAcceptAction::new().content(content),
                            ),
                        ))
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(client, async move |connection| {
                let caps = ClientCapabilities::new().elicitation(
                    ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
                );
                connection
                    .send_request(
                        InitializeRequest::new(ProtocolVersion::V1).client_capabilities(caps),
                    )
                    .block_task()
                    .await?;

                // Attach all sessions.
                let mut sessions = Vec::new();
                for id in &tids {
                    let sid = SessionId::new(id.to_string());
                    connection
                        .send_request(ResumeSessionRequest::new(sid.clone(), "/"))
                        .block_task()
                        .await?;
                    sessions.push(sid);
                }

                // Start MAX_CONCURRENT_PROMPTS concurrent prompts (filling all ACP run permits).
                let mut handles = Vec::new();
                for sid in sessions.iter().take(MAX_CONCURRENT_PROMPTS) {
                    let conn = connection.clone();
                    let sid = sid.clone();
                    handles.push(tokio::spawn(async move {
                        conn.send_request(PromptRequest::new(
                            sid,
                            vec![ContentBlock::from("Ask me a question")],
                        ))
                        .block_task()
                        .await
                    }));
                }

                // Wait until all MAX_CONCURRENT_PROMPTS runs are waiting on `ask_user`.
                while arrived_count.load(std::sync::atomic::Ordering::SeqCst)
                    < MAX_CONCURRENT_PROMPTS
                {
                    all_arrived.notified().await;
                }

                // 1. An extra prompt above MAX_CONCURRENT_PROMPTS is refused immediately with "busy".
                let overflow = connection
                    .send_request(PromptRequest::new(
                        sessions[MAX_CONCURRENT_PROMPTS].clone(),
                        vec![ContentBlock::from("Should be rejected cleanly")],
                    ))
                    .block_task()
                    .await
                    .unwrap_err();
                assert_eq!(overflow.code, ErrorCode::InvalidParams);
                assert_eq!(overflow.data.as_ref().unwrap()["kind"], json!("busy"));

                // 2. Cancel the first 2 waiting prompts — cancellation MUST NOT deadlock!
                for sid in sessions.iter().take(2) {
                    connection.send_notification(CancelNotification::new(sid.clone()))?;
                }
                for handle in handles.drain(..2) {
                    let stop = handle.await.unwrap()?;
                    assert_eq!(stop.stop_reason, StopReason::Cancelled);
                }

                // 3. Release answers for the remaining waiting prompts — AnswerPrompt MUST NOT deadlock!
                release_answers.add_permits(MAX_CONCURRENT_PROMPTS);
                for handle in handles {
                    let stop = handle.await.unwrap()?;
                    assert_eq!(stop.stop_reason, StopReason::EndTurn);
                }

                Ok(())
            }),
    )
    .await
    .expect("concurrent prompts must not deadlock answers or cancellation")
    .unwrap();

    provider_task.abort();
}

#[tokio::test]
async fn finding4_new_and_forked_sessions_persist_acp_cwd_without_workspace_grants() {
    let dir = tempfile::tempdir().unwrap();
    let real_gw = crate::gateway::Gateway::open(dir.path()).unwrap();
    let duplex = DuplexGateway::connect(real_gw.clone());

    let (server, client) = agent_client_protocol::Channel::duplex();
    let gw = duplex.clone();
    tokio::spawn(async move {
        (serve_on(gw, None, server).await).ignore();
    });

    let (alpha_id, beta_id, forked_alpha_id) = agent_client_protocol::Client
        .builder()
        .connect_with(client, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;

            // Create two sessions in distinct non-root workspaces.
            let alpha = connection
                .send_request(NewSessionRequest::new("/workspace/repo-alpha"))
                .block_task()
                .await?
                .session_id;
            let beta = connection
                .send_request(NewSessionRequest::new("/workspace/repo-beta"))
                .block_task()
                .await?
                .session_id;

            // Fork alpha into the same workspace.
            let forked_alpha = connection
                .send_request(ForkSessionRequest::new(
                    alpha.clone(),
                    "/workspace/repo-alpha",
                ))
                .block_task()
                .await?
                .session_id;

            // Control chars in cwd are refused.
            let bad = connection
                .send_request(NewSessionRequest::new("/workspace/\nbad"))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(bad.code, ErrorCode::InvalidParams);

            // Listing /workspace/repo-alpha finds both the new and forked sessions with exact cwd.
            let listed_alpha = connection
                .send_request(
                    ListSessionsRequest::new().cwd(PathBuf::from("/workspace/repo-alpha")),
                )
                .block_task()
                .await?;
            let alpha_ids: Vec<&str> = listed_alpha
                .sessions
                .iter()
                .map(|s| s.session_id.0.as_ref())
                .collect();
            assert_eq!(alpha_ids.len(), 2);
            assert!(alpha_ids.contains(&alpha.0.as_ref()));
            assert!(alpha_ids.contains(&forked_alpha.0.as_ref()));
            assert!(!alpha_ids.contains(&beta.0.as_ref()));
            for info in &listed_alpha.sessions {
                assert_eq!(info.cwd, PathBuf::from("/workspace/repo-alpha"));
            }

            // Listing "/" does NOT include the non-root workspace sessions.
            let listed_root = connection
                .send_request(ListSessionsRequest::new().cwd(PathBuf::from("/")))
                .block_task()
                .await?;
            assert!(listed_root.sessions.is_empty());

            Ok((alpha, beta, forked_alpha))
        })
        .await
        .unwrap();

    // Verify metadata is persisted on gateway threads AND confers zero project/workspace grants!
    let snap = real_gw.snapshot().unwrap();
    for (sid, expected_cwd) in [
        (&alpha_id, "/workspace/repo-alpha"),
        (&beta_id, "/workspace/repo-beta"),
        (&forked_alpha_id, "/workspace/repo-alpha"),
    ] {
        let id = Id::parse_str(sid.0.as_ref()).unwrap();
        let thread = snap.thread(id).unwrap();
        assert_eq!(thread.acp_cwd.as_deref(), Some(expected_cwd));
        assert!(thread.project.is_none());
        assert!(
            !thread
                .grant
                .capabilities
                .contains(&Capability::ReadWorkspace)
        );
        assert!(
            !thread
                .grant
                .capabilities
                .contains(&Capability::WriteWorkspace)
        );
        assert!(!thread.grant.capabilities.contains(&Capability::Execute));
    }
}

#[tokio::test]
async fn finding5_load_session_replays_attachment_only_and_image_only_turns() {
    let dir = tempfile::tempdir().unwrap();
    let real_gw = crate::gateway::Gateway::open(dir.path()).unwrap();
    let (model, mut provider_rx) = start_mock_provider(&real_gw).await;
    let duplex = DuplexGateway::connect(real_gw.clone());

    let Reply::Thread(thread) = duplex
        .call(Command::CreateThread {
            title: "Attachments".into(),
            mode: Mode::Chat,
        })
        .await
        .unwrap()
    else {
        panic!("expected Thread");
    };
    let thread_id = thread.id;
    duplex
        .call(Command::ConfigureThread {
            id: thread_id,
            mode: Mode::Chat,
            model: Some(model),
            subagent_models: BTreeSet::new(),
        })
        .await
        .unwrap();

    // Answer two real attachment-only / image-only prompts.
    let provider_task = tokio::spawn(async move {
        provider_rx
            .recv()
            .await
            .unwrap()
            .respond_text("Read your attached file.")
            .await;
        provider_rx
            .recv()
            .await
            .unwrap()
            .respond_text("Saw your screenshot.")
            .await;
    });

    let updates: Arc<Mutex<Vec<SessionUpdate>>> = Arc::default();
    let updates_ref = Arc::clone(&updates);
    let updates_in = Arc::clone(&updates);

    let (server, client) = agent_client_protocol::Channel::duplex();
    let gw = duplex.clone();
    tokio::spawn(async move {
        (serve_on(gw, None, server).await).ignore();
    });

    let png_encoded = png_b64();
    let png_expected = png_encoded.clone();
    agent_client_protocol::Client
        .builder()
        .on_receive_notification(
            async move |note: SessionNotification, _cx| {
                updates_ref.lock().unwrap().push(note.update);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(client, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let sid = SessionId::new(thread_id.to_string());
            connection
                .send_request(ResumeSessionRequest::new(sid.clone(), "/"))
                .block_task()
                .await?;

            // Turn 1: text-attachment-only (no caption text).
            let r1 = connection
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Resource(EmbeddedResource::new(
                        EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(
                            "fn main() {}",
                            "file:///repo/main.rs",
                        )),
                    ))],
                ))
                .block_task()
                .await?;
            assert_eq!(r1.stop_reason, StopReason::EndTurn);

            // Turn 2: image-only (no caption text).
            let r2 = connection
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Image(
                        ImageContent::new(png_encoded, "image/png").uri("file:///shot.png"),
                    )],
                ))
                .block_task()
                .await?;
            assert_eq!(r2.stop_reason, StopReason::EndTurn);

            // Close, clear live updates, and reload via session/load.
            connection
                .send_request(CloseSessionRequest::new(sid.clone()))
                .block_task()
                .await?;
            updates_in.lock().unwrap().clear();
            connection
                .send_request(LoadSessionRequest::new(sid, "/"))
                .block_task()
                .await?;
            Ok(())
        })
        .await
        .unwrap();

    provider_task.await.unwrap();

    // Verify both attachment-only turns were replayed before their replies!
    let replayed = updates.lock().unwrap().clone();
    let user_blocks: Vec<ContentBlock> = replayed
        .iter()
        .filter_map(|u| match u {
            SessionUpdate::UserMessageChunk(chunk) => Some(chunk.content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        user_blocks.len(),
        2,
        "expected 2 user attachment blocks: {user_blocks:?}"
    );
    match &user_blocks[0] {
        ContentBlock::Resource(res) => match &res.resource {
            EmbeddedResourceResource::TextResourceContents(txt) => {
                assert_eq!(txt.text, "fn main() {}");
                assert_eq!(txt.uri, "main.rs");
            }
            other => panic!("expected text resource, got {other:?}"),
        },
        other => panic!("expected Resource block, got {other:?}"),
    }
    match &user_blocks[1] {
        ContentBlock::Image(img) => {
            assert_eq!(img.mime_type, "image/png");
            assert_eq!(img.data, png_expected);
            assert_eq!(img.uri.as_deref(), Some("shot.png"));
        }
        other => panic!("expected Image block, got {other:?}"),
    }

    // Also verify fallback ResourceLink when an image blob is missing from ReadImage.
    let mut mock_thread = Thread::new("MissingImg".into(), Mode::Chat);
    let missing_digest = runtime_id("missing");
    let mut msg = Message::new(Role::User, String::new(), 100, CodingBackend::Native);
    msg.attachments
        .push(TextAttachment::new("notes.txt".into(), "hello".into()));
    msg.images.push(ImageAttachment {
        name: "lost.png".into(),
        media_type: a206_core::ImageType::Png,
        digest: missing_digest.clone(),
        size: 128,
    });
    mock_thread.messages.push(msg);
    let mock_gw = MockGateway::with_threads(vec![mock_thread], Scenario::QuickEcho);
    let fallback_updates =
        protocol::replay_updates(&mock_gw, &mock_gw.thread_clone(mock_gw.first_id()).messages)
            .await;
    assert!(fallback_updates.iter().any(|u| matches!(
        u,
        SessionUpdate::UserMessageChunk(ContentChunk {
            content: ContentBlock::ResourceLink(link),
            ..
        }) if link.name == "lost.png" && link.uri == format!("image://{missing_digest}")
    )));
}

#[tokio::test]
async fn finding6_external_acp_backend_hides_and_refuses_model_and_effort_controls() {
    let mut thread = Thread::new("External Agent".into(), Mode::Code);
    let agent_name = runtime_id("vendor-acp");
    thread.backend = CodingBackend::Acp;
    thread.acp_agent = Some(agent_name.clone());
    let thread_id = thread.id;

    let gateway = MockGateway::with_threads(vec![thread], Scenario::QuickEcho);
    let live_model = runtime_id("live-m");
    let effort_level = runtime_id("eff");
    let (_p, keys) = gateway.add_catalog(
        "LiveProvider",
        vec![(live_model.clone(), vec![effort_level.clone()])],
        false,
    );
    let key = keys[0].clone();

    let (server, client) = agent_client_protocol::Channel::duplex();
    let gw = gateway.clone();
    tokio::spawn(async move {
        (serve_on(gw, None, server).await).ignore();
    });

    let model_id_str = canonical_model_id(&key);
    let eff_clone = effort_level.clone();
    let expected_agent = agent_name.clone();
    agent_client_protocol::Client
        .builder()
        .connect_with(client, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;

            // session/list reports backend="acp" and omits catalog model/effort.
            let listed = connection
                .send_request(ListSessionsRequest::new())
                .block_task()
                .await?;
            let meta = listed.sessions[0].meta.as_ref().unwrap();
            assert_eq!(meta["backend"], json!("acp"));
            assert_eq!(meta["acpAgent"], json!(expected_agent));
            assert!(meta.get("model").is_none());
            assert!(meta.get("effort").is_none());

            // session/resume hides model and thought_level config options on external ACP thread.
            let sid = SessionId::new(thread_id.to_string());
            let resumed = connection
                .send_request(ResumeSessionRequest::new(sid.clone(), "/"))
                .block_task()
                .await?;
            let opt_ids: Vec<&str> = resumed
                .config_options
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|o| o.id.0.as_ref())
                .collect();
            assert_eq!(opt_ids, vec![CONFIG_MODE]);

            // 1. session/set_model refused with conflict
            let err = connection
                .send_request(SetSessionModelRequest::new(
                    sid.clone(),
                    model_id_str.clone(),
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams);
            assert_eq!(err.data.as_ref().unwrap()["kind"], json!("conflict"));

            // 2. session/set_config_option(model) refused with conflict
            let err = connection
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    CONFIG_MODEL,
                    model_id_str.as_str(),
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.data.as_ref().unwrap()["kind"], json!("conflict"));

            // 3. session/set_config_option(thought_level) refused with conflict
            let err = connection
                .send_request(SetSessionConfigOptionRequest::new(
                    sid.clone(),
                    CONFIG_THOUGHT_LEVEL,
                    eff_clone.as_str(),
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.data.as_ref().unwrap()["kind"], json!("conflict"));

            // 4. /model and /effort slash commands refused with conflict
            let err = connection
                .send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::from(format!("/model {model_id_str}"))],
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.data.as_ref().unwrap()["kind"], json!("conflict"));

            let err = connection
                .send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::from(format!("/effort {eff_clone}"))],
                ))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(err.data.as_ref().unwrap()["kind"], json!("conflict"));

            Ok(())
        })
        .await
        .unwrap();

    // Neither ConfigureThread nor SetEffort was ever issued for the external ACP thread.
    let commands = &gateway.inner.lock().unwrap().commands;
    assert!(
        !commands.iter().any(|c| matches!(
            c,
            Command::ConfigureThread { .. } | Command::SetEffort { .. }
        )),
        "external ACP backend must not accept catalog model/effort mutations: {commands:?}"
    );
}

#[tokio::test]
async fn external_acp_sessions_are_not_offered_model_or_effort_commands() {
    let mut external = Thread::new("External Agent".into(), Mode::Code);
    external.backend = CodingBackend::Acp;
    external.acp_agent = Some(runtime_id("vendor-acp"));
    let external_id = external.id;
    let mut codex = Thread::new("Codex Agent".into(), Mode::Code);
    codex.backend = CodingBackend::Codex;
    let codex_id = codex.id;
    let mut claude = Thread::new("Claude Agent".into(), Mode::Code);
    claude.backend = CodingBackend::ClaudeAgent;
    let claude_id = claude.id;
    let native = Thread::new("Native".into(), Mode::Chat);
    let native_id = native.id;
    let gateway =
        MockGateway::with_threads(vec![external, codex, claude, native], Scenario::QuickEcho);
    let (agent, editor) = agent_client_protocol::Channel::duplex();
    tokio::spawn(serve_on(gateway.clone(), None, agent));

    let offered = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
    let seen = offered.clone();
    agent_client_protocol::Client
        .builder()
        .on_receive_notification(
            async move |notification: SessionNotification, _connection| {
                if let SessionUpdate::AvailableCommandsUpdate(commands) = notification.update {
                    seen.lock().unwrap().push((
                        notification.session_id.0.to_string(),
                        commands
                            .available_commands
                            .into_iter()
                            .map(|c| c.name)
                            .collect(),
                    ));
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
            for id in [external_id, codex_id, claude_id, native_id] {
                connection
                    .send_request(ResumeSessionRequest::new(
                        SessionId::new(id.to_string()),
                        "/",
                    ))
                    .block_task()
                    .await?;
            }
            tokio::time::sleep(POLL).await;
            Ok(())
        })
        .await
        .unwrap();

    let offered = offered.lock().unwrap();
    let names = |id: Id| {
        offered
            .iter()
            .find(|(session, _)| *session == id.to_string())
            .map(|(_, names)| names.clone())
            .expect("commands were advertised for the session")
    };
    let external_names = names(external_id);
    let codex_names = names(codex_id);
    let claude_names = names(claude_id);
    let native_names = names(native_id);
    for hidden in ["model", "effort"] {
        assert!(
            !external_names.iter().any(|n| n == hidden),
            "{external_names:?}"
        );
        assert!(codex_names.iter().any(|n| n == hidden), "{codex_names:?}");
        assert!(claude_names.iter().any(|n| n == hidden), "{claude_names:?}");
        assert!(native_names.iter().any(|n| n == hidden), "{native_names:?}");
    }
    for native_only in ["compact", "pause", "resume"] {
        for non_native in [&external_names, &codex_names, &claude_names] {
            assert!(
                !non_native.iter().any(|n| n == native_only),
                "{native_only} should be omitted for non-native backend: {non_native:?}"
            );
        }
        assert!(
            native_names.iter().any(|n| n == native_only),
            "{native_only} should be offered for native backend: {native_names:?}"
        );
    }
    for shared in ["rename", "mode", "stop"] {
        for list in [&external_names, &codex_names, &claude_names, &native_names] {
            assert!(list.iter().any(|n| n == shared), "{list:?}");
        }
    }
}

#[tokio::test]
async fn finding7_compact_cancellation_stops_compaction_and_preserves_operation_ownership() {
    let dir = tempfile::tempdir().unwrap();
    let real_gw = crate::gateway::Gateway::open(dir.path()).unwrap();
    let (model, mut provider_rx) = start_mock_provider(&real_gw).await;
    let duplex = DuplexGateway::connect(real_gw.clone());

    // Create a conversation with 2 completed turns so compaction has older history to summarize.
    let Reply::Thread(thread) = duplex
        .call(Command::CreateThread {
            title: "Long Chat".into(),
            mode: Mode::Chat,
        })
        .await
        .unwrap()
    else {
        panic!("expected Thread");
    };
    let thread_id = thread.id;
    duplex
        .call(Command::ConfigureThread {
            id: thread_id,
            mode: Mode::Chat,
            model: Some(model),
            subagent_models: BTreeSet::new(),
        })
        .await
        .unwrap();

    for turn in 1..=2 {
        let gw = duplex.clone();
        let text = format!("Turn {turn}: {}", "x".repeat(400));
        let send_task = tokio::spawn(async move {
            gw.call(Command::Send {
                thread: thread_id,
                text,
                attachments: Vec::new(),
                images: Vec::new(),
            })
            .await
        });
        provider_rx
            .recv()
            .await
            .unwrap()
            .respond_text(&format!("Reply {turn}: {}", "y".repeat(400)))
            .await;
        assert!(matches!(send_task.await.unwrap(), Some(Reply::Thread(_))));
    }
    let before_count = real_gw
        .snapshot()
        .unwrap()
        .thread(thread_id)
        .unwrap()
        .messages
        .len();
    assert_eq!(before_count, 4);

    // Part A: Start `/compact` over ACP; while the summary model request is held open,
    // send `session/cancel` and verify compaction cancels cleanly with no summary saved.
    let (server, client) = agent_client_protocol::Channel::duplex();
    let gw = duplex.clone();
    tokio::spawn(async move {
        (serve_on(gw, None, server).await).ignore();
    });

    let summary_started = Arc::new(tokio::sync::Notify::new());
    let summary_started_ref = Arc::clone(&summary_started);
    let hold_summary = tokio::spawn(async move {
        let req = provider_rx.recv().await.unwrap();
        summary_started_ref.notify_one();
        // Hold the stream open until cancelled (never completes on its own).
        let _keep_feed_open = req.feed;
        std::future::pending::<()>().await;
    });

    let summary_wait = Arc::clone(&summary_started);
    tokio::time::timeout(
        Duration::from_secs(10),
        agent_client_protocol::Client
            .builder()
            .connect_with(client, async move |connection| {
                connection
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let sid = SessionId::new(thread_id.to_string());
                connection
                    .send_request(ResumeSessionRequest::new(sid.clone(), "/"))
                    .block_task()
                    .await?;

                let conn = connection.clone();
                let compact_sid = sid.clone();
                let compact_task = tokio::spawn(async move {
                    conn.send_request(PromptRequest::new(
                        compact_sid,
                        vec![ContentBlock::from("/compact")],
                    ))
                    .block_task()
                    .await
                });

                // Wait until the gateway actually sent the summarization request to the model.
                summary_wait.notified().await;
                connection.send_notification(CancelNotification::new(sid))?;

                let result = compact_task.await.unwrap()?;
                assert_eq!(result.stop_reason, StopReason::Cancelled);
                Ok(())
            }),
    )
    .await
    .expect("/compact cancellation must not hang")
    .unwrap();
    hold_summary.abort();

    let after_cancel = real_gw
        .snapshot()
        .unwrap()
        .thread(thread_id)
        .unwrap()
        .clone();
    assert_eq!(after_cancel.messages.len(), before_count);
    assert!(after_cancel.compacting.is_none());
    assert_eq!(after_cancel.state, RunState::Complete);

    // Part B: Operation ownership — a late `CancelRunOf` carrying a finished compaction's
    // operation ID must NOT cancel a subsequent run started by another client!
    let (model2, mut provider_rx2) = start_mock_provider(&real_gw).await;
    duplex
        .call(Command::ConfigureThread {
            id: thread_id,
            mode: Mode::Chat,
            model: Some(model2),
            subagent_models: BTreeSet::new(),
        })
        .await
        .unwrap();

    let finished_op = Id::new_v4();
    let compact_done = {
        let gw = duplex.clone();
        tokio::spawn(async move {
            gw.call(Command::CompactThreadAs {
                thread: thread_id,
                operation: finished_op,
            })
            .await
        })
    };
    provider_rx2
        .recv()
        .await
        .unwrap()
        .respond_text("Concise summary.")
        .await;
    assert!(matches!(
        compact_done.await.unwrap(),
        Some(Reply::Thread(_))
    ));

    // Start another client's run on the same thread.
    let next_run = {
        let gw = duplex.clone();
        tokio::spawn(async move {
            gw.call(Command::Send {
                thread: thread_id,
                text: "Next client prompt".into(),
                attachments: Vec::new(),
                images: Vec::new(),
            })
            .await
        })
    };
    let next_req = provider_rx2.recv().await.unwrap();

    // Late cancel with `finished_op` MUST be rejected and leave `next_run` alive!
    let late_cancel = duplex
        .call(Command::CancelRunOf {
            thread: thread_id,
            message: finished_op,
        })
        .await;
    assert!(
        matches!(late_cancel, Some(Reply::Error(ref r)) if r.kind == ErrorKind::NotFound),
        "late cancel for finished compaction must be rejected: {late_cancel:?}"
    );
    next_req.respond_text("Next client finished intact.").await;
    match next_run.await.unwrap() {
        Some(Reply::Thread(t)) => assert_eq!(t.state, RunState::Complete),
        other => panic!("subsequent run should complete unharmed, got {other:?}"),
    }
}

#[tokio::test]
async fn staffed_and_helper_acp_forks_preserve_identity_and_fixed_mode() {
    let dir = tempfile::tempdir().unwrap();
    let real_gw = crate::gateway::Gateway::open(dir.path()).unwrap();
    let duplex = DuplexGateway::connect(real_gw.clone());

    let staffed_agent = a206_core::agents::ThreadAgent {
        id: runtime_id("ops-agent"),
        name: "Ops".into(),
        digest: String::new(),
        role: "Operator".into(),
        personality: None,
        instructions: String::new(),
        skills: Vec::new(),
        deleted: false,
    };
    let helper_agent = a206_core::agents::ThreadAgent {
        id: runtime_id("mgr-agent"),
        name: "Mgr".into(),
        digest: String::new(),
        role: "Manager".into(),
        personality: None,
        instructions: String::new(),
        skills: Vec::new(),
        deleted: false,
    };

    let mut staffed = Thread::new("Ops Session".into(), Mode::Operate);
    staffed.agent = Some(Box::new(staffed_agent.clone()));
    let staffed_id = staffed.id;

    let mut helper = Thread::new("Mgr Helper".into(), Mode::Manage);
    helper.works_as = Some(Box::new(helper_agent.clone()));
    let helper_id = helper.id;

    let plain = Thread::new("Plain".into(), Mode::Chat);
    let plain_id = plain.id;

    {
        let mut store = real_gw.store_for_test();
        store.state.threads.push(staffed);
        store.state.threads.push(helper);
        store.state.threads.push(plain);
        store.persist(None).unwrap();
    }

    // Fork both staffed Operate and helper Manage conversations through ACP.
    let (server, client) = agent_client_protocol::Channel::duplex();
    let gw = duplex.clone();
    let srv = tokio::spawn(async move { serve_on(gw, None, server).await });
    let (staffed_fork_id, helper_fork_id) = agent_client_protocol::Client
        .builder()
        .connect_with(client, async move |connection| {
            connection
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let staffed_fork = connection
                .send_request(ForkSessionRequest::new(staffed_id.to_string(), "/ops"))
                .block_task()
                .await?;
            let staffed_modes = staffed_fork.modes.expect("staffed fork reports modes");
            assert_eq!(staffed_modes.current_mode_id.0.as_ref(), "operate");
            assert_eq!(staffed_modes.available_modes.len(), 1);

            let helper_fork = connection
                .send_request(ForkSessionRequest::new(helper_id.to_string(), "/mgr"))
                .block_task()
                .await?;
            let helper_modes = helper_fork.modes.expect("helper fork reports modes");
            assert_eq!(helper_modes.current_mode_id.0.as_ref(), "manage");
            assert_eq!(helper_modes.available_modes.len(), 1);

            Ok((staffed_fork.session_id, helper_fork.session_id))
        })
        .await
        .unwrap();
    srv.await.unwrap().unwrap();

    let snapshot = real_gw.snapshot().unwrap();
    let staffed_fork = snapshot
        .thread(Id::parse_str(staffed_fork_id.0.as_ref()).unwrap())
        .unwrap();
    assert_eq!(staffed_fork.mode, Mode::Operate);
    assert_eq!(
        staffed_fork.agent.as_deref().map(|a| a.id.as_str()),
        Some(staffed_agent.id.as_str())
    );
    let helper_fork = snapshot
        .thread(Id::parse_str(helper_fork_id.0.as_ref()).unwrap())
        .unwrap();
    assert_eq!(helper_fork.mode, Mode::Manage);
    assert_eq!(
        helper_fork.works_as.as_deref().map(|a| a.id.as_str()),
        Some(helper_agent.id.as_str())
    );

    // Explicit invalid mode overrides on ForkThread are rejected with the same
    // fixed-mode rules as ConfigureThread.
    let bad_staffed = duplex
        .call(Command::ForkThread {
            source: staffed_id,
            up_to_message: None,
            title: Some("Bad Staffed Fork".into()),
            mode: Some(Mode::Chat),
            cwd: None,
        })
        .await;
    assert!(
        matches!(bad_staffed, Some(Reply::Error(ref r)) if r.kind == ErrorKind::PermissionDenied),
        "expected PermissionDenied overriding staffed fork mode, got {bad_staffed:?}"
    );

    let bad_helper = duplex
        .call(Command::ForkThread {
            source: helper_id,
            up_to_message: None,
            title: Some("Bad Helper Fork".into()),
            mode: Some(Mode::Chat),
            cwd: None,
        })
        .await;
    assert!(
        matches!(bad_helper, Some(Reply::Error(ref r)) if r.kind == ErrorKind::PermissionDenied),
        "expected PermissionDenied overriding helper fork mode, got {bad_helper:?}"
    );

    let bad_plain = duplex
        .call(Command::ForkThread {
            source: plain_id,
            up_to_message: None,
            title: Some("Bad Plain Fork".into()),
            mode: Some(Mode::Operate),
            cwd: None,
        })
        .await;
    assert!(
        matches!(bad_plain, Some(Reply::Error(ref r)) if r.kind == ErrorKind::InvalidRequest),
        "expected InvalidRequest for agent-only mode on plain fork, got {bad_plain:?}"
    );

    // Passing the same fixed mode explicitly succeeds cleanly.
    let same_mode = duplex
        .call(Command::ForkThread {
            source: staffed_id,
            up_to_message: None,
            title: Some("Same Mode Staffed Fork".into()),
            mode: Some(Mode::Operate),
            cwd: None,
        })
        .await;
    match same_mode {
        Some(Reply::Thread(t)) => {
            assert_eq!(t.mode, Mode::Operate);
            assert_eq!(
                t.agent.as_deref().map(|a| a.id.as_str()),
                Some(staffed_agent.id.as_str())
            );
        }
        other => panic!("expected Thread keeping Operate mode, got {other:?}"),
    }
}
