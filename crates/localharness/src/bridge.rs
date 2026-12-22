//! Gateway-backed session bridge and turn event mirror (`INT-019`).
//!
//! Decouples the wire transports (`stdio` and loopback `ws`) from Agent 206's
//! `Client` via [`HarnessBackend`]. Every operation translates directly to
//! standard `a206_core::Command` messages so gateway policy, approvals, budgets
//! and vault isolation remain the sole authority.
use crate::proto::{
    AnswerPromptRequest, AnswerPromptResult, CancelTurnRequest, CancelTurnResult, CatalogModel,
    CreateSessionRequest, GetSessionRequest, HarnessEvent, HarnessRequest, HarnessResult,
    InitializeRequest, InitializeResult, ResolveApprovalRequest, ResolveApprovalResult,
    SendTurnAccepted, SendTurnRequest, ServerCapabilities, SessionDetail, SessionSummary,
    StructuredError, TurnEvent, WireRequest, WireResponse, WireServerMessage, parse_arguments,
};
use crate::{
    DEFAULT_POLL_INTERVAL, MAX_FRAME_BYTES, PROTOCOL_VERSION, SERVER_NAME, SERVER_VERSION,
};
use a206_core::{
    ApprovalRequest, Command, Event, EventKind, Id, Ignore, Mode, Reply, Role, Thread, ToolCall,
    ToolCallState, UserPrompt,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;

/// Maximum bytes of tool output forwarded in a single `ToolResult` event.
const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

/// Maximum time to wait for active turn tasks to settle on shutdown/disconnect.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors talking to the underlying Agent 206 gateway backend.
#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("gateway client call failed")]
    Client(#[from] a206_runtime::client::ClientError),
    #[error("gateway unavailable: {0}")]
    Unavailable(String),
}

impl BackendError {
    pub(crate) fn to_structured(&self) -> StructuredError {
        let mut causes = Vec::new();
        let mut current = std::error::Error::source(self);
        while let Some(cause) = current {
            causes.push(cause.to_string());
            current = cause.source();
        }
        StructuredError {
            code: "unavailable".to_owned(),
            message: self.to_string(),
            correlation_id: None,
            causes,
        }
    }
}

/// Async gateway command transport used by the local harness bridge.
pub trait HarnessBackend: Clone + Send + Sync + 'static {
    fn call(&self, command: Command) -> impl Future<Output = Result<Reply, BackendError>> + Send;
}

impl HarnessBackend for a206_runtime::client::Client {
    async fn call(&self, command: Command) -> Result<Reply, BackendError> {
        a206_runtime::client::Client::call(self, command)
            .await
            .map_err(BackendError::Client)
    }
}

/// Outstanding requests the gateway serves per connection before it stops
/// reading further commands from that connection.
const GATEWAY_REQUEST_SLOTS: usize = 16;

/// Request slots kept free for short control commands (snapshots, event polls,
/// approval decisions, prompt answers, cancellations).
const CONTROL_RESERVE_SLOTS: usize = 4;

/// Most turns the bridge keeps in flight on one gateway connection.
///
/// Each turn holds a `Send` request open until it ends, and a run waiting for an
/// approval or an answer does not release it. Every other command travels over
/// the same connection, so if turns could take all of the gateway's slots, the
/// decision that would unblock them could never be delivered.
pub const DEFAULT_MAX_CONCURRENT_TURNS: usize = GATEWAY_REQUEST_SLOTS - CONTROL_RESERVE_SLOTS;

/// Shared cap on turns in flight over one gateway connection.
///
/// Clones share the same budget, so every [`SessionBridge`] built from one
/// [`BridgeConfig`] (all WebSocket connections of a server) draws from it.
#[derive(Debug, Clone)]
pub struct TurnSlots {
    permits: Arc<Semaphore>,
    capacity: usize,
}

impl TurnSlots {
    pub fn new(capacity: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(capacity)),
            capacity,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Reserve a slot for one turn, or `None` when all are taken.
    fn try_acquire(&self) -> Option<OwnedSemaphorePermit> {
        self.permits.clone().try_acquire_owned().ok()
    }
}

impl Default for TurnSlots {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CONCURRENT_TURNS)
    }
}

/// Tuning knobs for a [`SessionBridge`].
#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub poll_interval: Duration,
    pub max_frame_bytes: usize,
    /// Turn budget shared by every bridge cloned from this configuration.
    pub turn_slots: TurnSlots,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
            max_frame_bytes: MAX_FRAME_BYTES,
            turn_slots: TurnSlots::default(),
        }
    }
}

struct ActiveTurn {
    turn_id: Id,
    cancelled: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    origin_message: Arc<Mutex<Option<Id>>>,
    task: JoinHandle<()>,
}

/// Per-connection bridge state driving gateway commands and streaming turns.
pub struct SessionBridge<B: HarnessBackend> {
    backend: B,
    config: BridgeConfig,
    initialized: bool,
    shutdown_requested: bool,
    event_tx: mpsc::Sender<WireServerMessage>,
    active_turns: HashMap<Id, ActiveTurn>,
}

impl<B: HarnessBackend> SessionBridge<B> {
    pub fn new(
        backend: B,
        config: BridgeConfig,
        event_tx: mpsc::Sender<WireServerMessage>,
    ) -> Self {
        Self {
            backend,
            config,
            initialized: false,
            shutdown_requested: false,
            event_tx,
            active_turns: HashMap::new(),
        }
    }

    pub fn shutdown_requested(&self) -> bool {
        self.shutdown_requested
    }

    /// Reap any turn tasks that have already completed.
    fn reap_finished_turns(&mut self) {
        self.active_turns
            .retain(|_, active| !active.task.is_finished());
    }

    /// Execute one decoded wire request and return its correlated response.
    pub async fn handle_request(&mut self, wire: WireRequest) -> WireResponse {
        self.reap_finished_turns();
        let id = wire.id;
        match wire.request {
            HarnessRequest::Initialize(req) => self.handle_initialize(id, req).await,
            HarnessRequest::Shutdown(_) => {
                self.shutdown_requested = true;
                self.shutdown().await;
                WireResponse::ok(id, HarnessResult::Shutdown { ok: true })
            }
            other => {
                if !self.initialized {
                    return WireResponse::err(
                        id,
                        StructuredError::new(
                            "not_initialized",
                            "initialize must complete before issuing session requests",
                        ),
                    );
                }
                match other {
                    HarnessRequest::CreateSession(req) => self.handle_create_session(id, req).await,
                    HarnessRequest::GetSession(req) => self.handle_get_session(id, req).await,
                    HarnessRequest::ListSessions(_) => self.handle_list_sessions(id).await,
                    HarnessRequest::SendTurn(req) => self.handle_send_turn(id, req).await,
                    HarnessRequest::CancelTurn(req) => self.handle_cancel_turn(id, req).await,
                    HarnessRequest::ResolveApproval(req) => {
                        self.handle_resolve_approval(id, req).await
                    }
                    HarnessRequest::AnswerPrompt(req) => self.handle_answer_prompt(id, req).await,
                    HarnessRequest::Initialize(_) | HarnessRequest::Shutdown(_) => {
                        WireResponse::err(
                            id,
                            StructuredError::new("internal", "unexpected dispatch state"),
                        )
                    }
                }
            }
        }
    }

    async fn handle_initialize(&mut self, id: String, req: InitializeRequest) -> WireResponse {
        if req.protocol_version != PROTOCOL_VERSION {
            return WireResponse::err(
                id,
                StructuredError::new(
                    "unsupported_protocol_version",
                    format!(
                        "protocol version {} is not supported; expected {}",
                        req.protocol_version, PROTOCOL_VERSION
                    ),
                ),
            );
        }

        let snapshot = match self.backend.call(Command::Snapshot).await {
            Ok(Reply::Snapshot(snapshot)) => snapshot,
            Ok(Reply::Error(report)) => {
                return WireResponse::err(id, StructuredError::from_report(&report));
            }
            Ok(_) => {
                return WireResponse::err(
                    id,
                    StructuredError::new("protocol", "gateway did not return a snapshot"),
                );
            }
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "initialize snapshot failed"
                );
                return WireResponse::err(id, error.to_structured());
            }
        };

        let models = snapshot
            .catalogs
            .iter()
            .flat_map(|catalog| {
                catalog.models.iter().map(move |info| {
                    CatalogModel::from_catalog(
                        &catalog.source,
                        catalog.fetched_at,
                        catalog.expires_at,
                        info,
                    )
                })
            })
            .collect();

        self.initialized = true;
        tracing::info!(
            client_name = req.client_name.as_deref().unwrap_or("unknown"),
            client_version = req.client_version.as_deref().unwrap_or("unknown"),
            "localharness session initialized"
        );

        WireResponse::ok(
            id,
            HarnessResult::Initialize(InitializeResult {
                protocol_version: PROTOCOL_VERSION,
                server_name: SERVER_NAME.to_owned(),
                server_version: SERVER_VERSION.to_owned(),
                build_id: a206_core::BUILD_ID.to_owned(),
                capabilities: ServerCapabilities {
                    streaming: true,
                    approvals: true,
                    cancellation: true,
                    prompts: true,
                    multi_session: true,
                    max_frame_bytes: self.config.max_frame_bytes,
                },
                models,
            }),
        )
    }

    async fn handle_create_session(
        &mut self,
        id: String,
        req: CreateSessionRequest,
    ) -> WireResponse {
        if req.title.trim().is_empty() {
            return WireResponse::err(
                id,
                StructuredError::new("invalid_request", "session title must not be empty"),
            );
        }
        let mode = req.mode.unwrap_or(Mode::Chat);
        if mode.agent_only() {
            return WireResponse::err(
                id,
                StructuredError::new(
                    "invalid_request",
                    format!("mode {} is reserved for staffed agents", mode.label()),
                ),
            );
        }

        let mut thread = match self
            .backend
            .call(Command::CreateThread {
                title: req.title,
                mode,
            })
            .await
        {
            Ok(Reply::Thread(thread)) => *thread,
            Ok(Reply::Error(report)) => {
                return WireResponse::err(id, StructuredError::from_report(&report));
            }
            Ok(_) => {
                return WireResponse::err(
                    id,
                    StructuredError::new("protocol", "gateway did not return the created thread"),
                );
            }
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "create_session failed"
                );
                return WireResponse::err(id, error.to_structured());
            }
        };

        if let Some(model) = req.model {
            match self
                .backend
                .call(Command::ConfigureThread {
                    id: thread.id,
                    mode: thread.mode,
                    model: Some(model),
                    subagent_models: thread.subagent_models.clone(),
                })
                .await
            {
                Ok(Reply::Thread(updated)) => thread = *updated,
                Ok(Reply::Error(report)) => {
                    let error = StructuredError::from_report(&report);
                    return WireResponse::err(id, self.discard_created(thread.id, error).await);
                }
                Ok(_) => {
                    let error = StructuredError::new(
                        "protocol",
                        "gateway did not return the configured thread",
                    );
                    return WireResponse::err(id, self.discard_created(thread.id, error).await);
                }
                Err(error) => {
                    tracing::warn!(
                        error = &error as &dyn std::error::Error,
                        session_id = %thread.id,
                        "configure_thread during create_session failed"
                    );
                    let structured = error.to_structured();
                    return WireResponse::err(
                        id,
                        self.discard_created(thread.id, structured).await,
                    );
                }
            }
        }

        WireResponse::ok(
            id,
            HarnessResult::CreateSession(SessionSummary::from_thread(&thread)),
        )
    }

    /// Remove a conversation `create_session` saved but could not finish
    /// configuring, so a refused session leaves nothing in the conversation list.
    ///
    /// Returns `error`, with the cleanup failure appended to its causes when the
    /// conversation could not be removed (it then remains and the client is told).
    async fn discard_created(&self, session_id: Id, mut error: StructuredError) -> StructuredError {
        let cleanup = match self
            .backend
            .call(Command::DeleteThread { thread: session_id })
            .await
        {
            Ok(Reply::Error(report)) => Some(StructuredError::from_report(&report)),
            Ok(_) => None,
            Err(backend_error) => {
                tracing::warn!(
                    error = &backend_error as &dyn std::error::Error,
                    session_id = %session_id,
                    "could not remove the conversation of a failed create_session"
                );
                Some(backend_error.to_structured())
            }
        };
        if let Some(cleanup) = cleanup {
            tracing::warn!(
                session_id = %session_id,
                code = %cleanup.code,
                "create_session left its conversation behind after a failed configuration"
            );
            error.causes.push(format!(
                "conversation {session_id} was created but could not be removed ({}): {}",
                cleanup.code, cleanup.message
            ));
        }
        error
    }

    async fn handle_get_session(&mut self, id: String, req: GetSessionRequest) -> WireResponse {
        let snapshot = match self.backend.call(Command::Snapshot).await {
            Ok(Reply::Snapshot(snapshot)) => snapshot,
            Ok(Reply::Error(report)) => {
                return WireResponse::err(id, StructuredError::from_report(&report));
            }
            Ok(_) => {
                return WireResponse::err(
                    id,
                    StructuredError::new("protocol", "gateway did not return a snapshot"),
                );
            }
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "get_session failed"
                );
                return WireResponse::err(id, error.to_structured());
            }
        };

        match snapshot.thread(req.session_id) {
            Some(thread) => WireResponse::ok(
                id,
                HarnessResult::GetSession(SessionDetail::from_thread(thread)),
            ),
            None => WireResponse::err(
                id,
                StructuredError::new(
                    "not_found",
                    format!("session {} was not found", req.session_id),
                ),
            ),
        }
    }

    async fn handle_list_sessions(&mut self, id: String) -> WireResponse {
        let snapshot = match self.backend.call(Command::Snapshot).await {
            Ok(Reply::Snapshot(snapshot)) => snapshot,
            Ok(Reply::Error(report)) => {
                return WireResponse::err(id, StructuredError::from_report(&report));
            }
            Ok(_) => {
                return WireResponse::err(
                    id,
                    StructuredError::new("protocol", "gateway did not return a snapshot"),
                );
            }
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "list_sessions failed"
                );
                return WireResponse::err(id, error.to_structured());
            }
        };

        let sessions = snapshot
            .threads
            .iter()
            .map(SessionSummary::from_thread)
            .collect();
        WireResponse::ok(id, HarnessResult::ListSessions { sessions })
    }

    async fn handle_send_turn(&mut self, id: String, req: SendTurnRequest) -> WireResponse {
        if self.active_turns.contains_key(&req.session_id) {
            return WireResponse::err(
                id,
                StructuredError::new(
                    "conflict",
                    format!("session {} already has an active turn", req.session_id),
                ),
            );
        }

        let snapshot = match self.backend.call(Command::Snapshot).await {
            Ok(Reply::Snapshot(snapshot)) => snapshot,
            Ok(Reply::Error(report)) => {
                return WireResponse::err(id, StructuredError::from_report(&report));
            }
            Ok(_) => {
                return WireResponse::err(
                    id,
                    StructuredError::new("protocol", "gateway did not return a snapshot"),
                );
            }
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    session_id = %req.session_id,
                    "send_turn snapshot failed"
                );
                return WireResponse::err(id, error.to_structured());
            }
        };

        let Some(thread) = snapshot.thread(req.session_id) else {
            return WireResponse::err(
                id,
                StructuredError::new(
                    "not_found",
                    format!("session {} was not found", req.session_id),
                ),
            );
        };

        let Some(turn_permit) = self.config.turn_slots.try_acquire() else {
            return WireResponse::err(
                id,
                StructuredError::new(
                    "unavailable",
                    format!(
                        "{} turns are already running; wait for one to finish before starting another",
                        self.config.turn_slots.capacity()
                    ),
                ),
            );
        };

        let turn_id = Id::new_v4();
        let initial_cursor = snapshot.last_event;
        let mirror = TurnMirror::after(thread, &req.text);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        let origin_message = Arc::new(Mutex::new(None));

        let task = tokio::spawn(drive_turn(TurnContext {
            backend: self.backend.clone(),
            session_id: req.session_id,
            turn_id,
            text: req.text,
            attachments: req.attachments,
            initial_cursor,
            mirror,
            poll_interval: self.config.poll_interval,
            turn_permit: Some(turn_permit),
            cancelled: cancelled.clone(),
            cancel_notify: cancel_notify.clone(),
            origin_message: origin_message.clone(),
            event_tx: self.event_tx.clone(),
        }));

        self.active_turns.insert(
            req.session_id,
            ActiveTurn {
                turn_id,
                cancelled,
                cancel_notify,
                origin_message,
                task,
            },
        );

        WireResponse::ok(
            id,
            HarnessResult::SendTurn(SendTurnAccepted {
                session_id: req.session_id,
                turn_id,
            }),
        )
    }

    async fn handle_cancel_turn(&mut self, id: String, req: CancelTurnRequest) -> WireResponse {
        let Some(active) = self.active_turns.get(&req.session_id) else {
            // The gateway cannot tell which run a turn id names, so a cancel that
            // targets one must not fall through to the conversation-wide
            // `CancelRun`: that would stop a newer run another client started
            // after the named turn finished.
            if let Some(requested_turn) = req.turn_id {
                return WireResponse::err(
                    id,
                    StructuredError::new(
                        "not_found",
                        format!(
                            "turn {requested_turn} is not an active turn of session {}; it may have finished",
                            req.session_id
                        ),
                    ),
                );
            }
            // Without a turn id the caller asks for the session's run, whoever started it.
            return match self
                .backend
                .call(Command::CancelRun {
                    thread: req.session_id,
                })
                .await
            {
                Ok(Reply::Error(report)) => {
                    WireResponse::err(id, StructuredError::from_report(&report))
                }
                Ok(_) => WireResponse::ok(
                    id,
                    HarnessResult::CancelTurn(CancelTurnResult {
                        session_id: req.session_id,
                        turn_id: req.turn_id,
                        cancelled: true,
                    }),
                ),
                Err(error) => {
                    tracing::warn!(
                        error = &error as &dyn std::error::Error,
                        session_id = %req.session_id,
                        "cancel_turn failed"
                    );
                    WireResponse::err(id, error.to_structured())
                }
            };
        };

        if let Some(requested_turn) = req.turn_id
            && requested_turn != active.turn_id
        {
            return WireResponse::err(
                id,
                StructuredError::new(
                    "conflict",
                    format!(
                        "turn {requested_turn} is not the active turn {} for session {}",
                        active.turn_id, req.session_id
                    ),
                ),
            );
        }

        let turn_id = active.turn_id;
        active.cancelled.store(true, Ordering::SeqCst);
        active.cancel_notify.notify_waiters();
        let origin = *active
            .origin_message
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        let cancel_cmd = match origin {
            Some(message) => Some(Command::CancelRunOf {
                thread: req.session_id,
                message,
            }),
            // Only issue a conversation-wide cancel when the caller did not
            // target a specific turn. When a turn id was given and admission is
            // still unresolved (no originating message yet), `drive_turn` will
            // emit `CancelRunOf` once admitted and leave unrelated runs alone
            // if the `Send` was rejected.
            None if req.turn_id.is_none() => Some(Command::CancelRun {
                thread: req.session_id,
            }),
            None => None,
        };
        if let Some(cancel_cmd) = cancel_cmd
            && let Err(error) = self.backend.call(cancel_cmd).await
        {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                session_id = %req.session_id,
                "gateway cancel request failed"
            );
            return WireResponse::err(id, error.to_structured());
        }

        WireResponse::ok(
            id,
            HarnessResult::CancelTurn(CancelTurnResult {
                session_id: req.session_id,
                turn_id: Some(turn_id),
                cancelled: true,
            }),
        )
    }

    async fn handle_resolve_approval(
        &mut self,
        id: String,
        req: ResolveApprovalRequest,
    ) -> WireResponse {
        if req.digest.trim().is_empty() {
            return WireResponse::err(
                id,
                StructuredError::new(
                    "invalid_request",
                    "approval digest is required to bind the decision to the exact tool call",
                ),
            );
        }

        match self
            .backend
            .call(Command::ResolveApproval {
                thread: req.session_id,
                approval: req.approval_id,
                digest: req.digest,
                decision: req.decision,
            })
            .await
        {
            Ok(Reply::Error(report)) => {
                WireResponse::err(id, StructuredError::from_report(&report))
            }
            Ok(_) => WireResponse::ok(
                id,
                HarnessResult::ResolveApproval(ResolveApprovalResult {
                    session_id: req.session_id,
                    approval_id: req.approval_id,
                    decision: req.decision,
                }),
            ),
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    session_id = %req.session_id,
                    approval_id = %req.approval_id,
                    "resolve_approval failed"
                );
                WireResponse::err(id, error.to_structured())
            }
        }
    }

    async fn handle_answer_prompt(&mut self, id: String, req: AnswerPromptRequest) -> WireResponse {
        match self
            .backend
            .call(Command::AnswerPrompt {
                thread: req.session_id,
                prompt: req.prompt_id,
                answer: req.answer.into_answer(),
            })
            .await
        {
            Ok(Reply::Error(report)) => {
                WireResponse::err(id, StructuredError::from_report(&report))
            }
            Ok(_) => WireResponse::ok(
                id,
                HarnessResult::AnswerPrompt(AnswerPromptResult {
                    session_id: req.session_id,
                    prompt_id: req.prompt_id,
                }),
            ),
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    session_id = %req.session_id,
                    prompt_id = %req.prompt_id,
                    "answer_prompt failed"
                );
                WireResponse::err(id, error.to_structured())
            }
        }
    }

    /// Cancel all active bridge turns and await their clean completion.
    pub async fn shutdown(&mut self) {
        // Drop already-finished tasks (such as rejected `Send` calls) before
        // signalling or cancelling anything.
        self.reap_finished_turns();
        let active: Vec<(Id, ActiveTurn)> = self.active_turns.drain().collect();
        for (session_id, turn) in &active {
            turn.cancelled.store(true, Ordering::SeqCst);
            turn.cancel_notify.notify_waiters();
            let origin = *turn
                .origin_message
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // Only issue a message-scoped `CancelRunOf` for a confirmed turn.
            // When admission is still unresolved (no originating message yet),
            // never fall back to conversation-wide `CancelRun`, which would kill
            // an unrelated desktop or other-client run; `drive_turn` will send
            // `CancelRunOf` if its `Send` is admitted and nothing if rejected.
            if let Some(message) = origin {
                let cmd = Command::CancelRunOf {
                    thread: *session_id,
                    message,
                };
                if let Err(error) = self.backend.call(cmd).await {
                    tracing::warn!(
                        error = &error as &dyn std::error::Error,
                        session_id = %session_id,
                        "cancel during localharness shutdown failed"
                    );
                }
            }
        }

        let deadline = tokio::time::Instant::now() + SHUTDOWN_DRAIN_TIMEOUT;
        for (_, mut turn) in active {
            if tokio::time::timeout_at(deadline, &mut turn.task)
                .await
                .is_err()
            {
                turn.task.abort();
                // Aborted task's JoinError carries no actionable state during shutdown.
                turn.task.await.ignore();
            }
        }
    }
}

struct TurnContext<B: HarnessBackend> {
    backend: B,
    session_id: Id,
    turn_id: Id,
    text: String,
    attachments: Vec<a206_core::TextAttachment>,
    initial_cursor: u64,
    mirror: TurnMirror,
    poll_interval: Duration,
    /// Moved into the `Send` call task: held until the gateway answers, even if
    /// this task is aborted first.
    turn_permit: Option<OwnedSemaphorePermit>,
    cancelled: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    origin_message: Arc<Mutex<Option<Id>>>,
    event_tx: mpsc::Sender<WireServerMessage>,
}

async fn drive_turn<B: HarnessBackend>(mut ctx: TurnContext<B>) {
    let mut seq: u64 = 0;
    let mut cursor = ctx.initial_cursor;
    let mut cancel_sent = false;

    let mut sending = tokio::spawn({
        let backend = ctx.backend.clone();
        let thread = ctx.session_id;
        let text = ctx.text.clone();
        let attachments = ctx.attachments.clone();
        let turn_permit = ctx.turn_permit.take();
        async move {
            let _turn_permit = turn_permit;
            backend
                .call(Command::Send {
                    thread,
                    text,
                    attachments,
                    images: Vec::new(),
                })
                .await
        }
    });

    let send_result = loop {
        tokio::select! {
            result = &mut sending => break result,
            () = ctx.cancel_notify.notified(), if !cancel_sent => {
                if let Some(new_cursor) = refresh_turn(&mut ctx, &mut seq).await {
                    cursor = new_cursor;
                }
                if let Some(message) = ctx.mirror.origin_message {
                    cancel_sent = true;
                    if let Err(error) = ctx.backend.call(Command::CancelRunOf {
                        thread: ctx.session_id,
                        message,
                    }).await {
                        tracing::warn!(
                            error = &error as &dyn std::error::Error,
                            session_id = %ctx.session_id,
                            "cancel_run_of failed during active turn"
                        );
                    }
                }
            }
            () = tokio::time::sleep(ctx.poll_interval) => {
                if ctx.cancelled.load(Ordering::SeqCst) && !cancel_sent {
                    if let Some(new_cursor) = refresh_turn(&mut ctx, &mut seq).await {
                        cursor = new_cursor;
                    }
                    if let Some(message) = ctx.mirror.origin_message {
                        cancel_sent = true;
                        if let Err(error) = ctx.backend.call(Command::CancelRunOf {
                            thread: ctx.session_id,
                            message,
                        }).await {
                            tracing::warn!(
                                error = &error as &dyn std::error::Error,
                                session_id = %ctx.session_id,
                                "cancel_run_of failed during poll"
                            );
                        }
                    }
                }
                let changed = match ctx.backend.call(Command::Events { after: cursor }).await {
                    Ok(Reply::Events(events)) => {
                        if let Some(last) = events.last() {
                            cursor = last.sequence;
                        }
                        events_touch_thread(&events, ctx.session_id)
                    }
                    _ => true,
                };
                if changed && let Some(new_cursor) = refresh_turn(&mut ctx, &mut seq).await {
                    cursor = new_cursor;
                }
            }
        }
    };

    // Flush any remaining assistant deltas or tool results before TurnComplete.
    let _ = refresh_turn(&mut ctx, &mut seq).await;

    let terminal = match send_result {
        Ok(Ok(Reply::Thread(thread))) => TurnEvent::TurnComplete {
            state: thread.state,
            error: thread.error.as_ref().map(StructuredError::from_report),
        },
        Ok(Ok(Reply::Error(report))) => TurnEvent::Error {
            error: StructuredError::from_report(&report),
        },
        Ok(Ok(_)) => TurnEvent::Error {
            error: StructuredError::new("protocol", "unexpected gateway reply for Send command"),
        },
        Ok(Err(error)) => TurnEvent::Error {
            error: error.to_structured(),
        },
        Err(join_error) => TurnEvent::Error {
            error: StructuredError::new(
                "internal",
                format!("turn dispatch task terminated unexpectedly: {join_error}"),
            ),
        },
    };
    emit_event(
        &ctx.event_tx,
        ctx.session_id,
        ctx.turn_id,
        &mut seq,
        terminal,
    )
    .await;
}

async fn refresh_turn<B: HarnessBackend>(ctx: &mut TurnContext<B>, seq: &mut u64) -> Option<u64> {
    let Ok(Reply::Snapshot(snapshot)) = ctx.backend.call(Command::Snapshot).await else {
        return None;
    };
    let Some(thread) = snapshot.thread(ctx.session_id) else {
        return Some(snapshot.last_event);
    };
    let updates = ctx.mirror.diff(thread);
    if let Some(origin) = ctx.mirror.origin_message {
        *ctx.origin_message
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(origin);
    }
    for payload in updates {
        emit_event(&ctx.event_tx, ctx.session_id, ctx.turn_id, seq, payload).await;
    }
    Some(snapshot.last_event)
}

async fn emit_event(
    event_tx: &mpsc::Sender<WireServerMessage>,
    session_id: Id,
    turn_id: Id,
    seq: &mut u64,
    payload: TurnEvent,
) {
    *seq += 1;
    let message = WireServerMessage::Event(HarnessEvent {
        session_id,
        turn_id,
        sequence: *seq,
        payload,
    });
    // The transport already closed; there is no peer left to receive the event.
    event_tx.send(message).await.ignore();
}

fn events_touch_thread(events: &[Event], thread: Id) -> bool {
    events.iter().any(|event| match &event.kind {
        EventKind::ThreadChanged { id } => *id == thread,
        EventKind::ApprovalRequested { thread: id, .. }
        | EventKind::ApprovalResolved { thread: id, .. }
        | EventKind::PromptRequested { thread: id, .. }
        | EventKind::PromptResolved { thread: id, .. }
        | EventKind::RunEnded { thread: id, .. }
        | EventKind::BackendActivity { thread: id, .. } => *id == thread,
        _ => false,
    })
}

/// Incremental diff state tracking what has already been emitted for one turn.
#[derive(Debug, Default)]
struct TurnMirror {
    earlier_messages: BTreeSet<Id>,
    sent_text: BTreeMap<Id, (String, String)>,
    seen_calls: BTreeMap<String, ToolCallState>,
    seen_approvals: BTreeSet<Id>,
    seen_prompts: BTreeSet<Id>,
    prompt_text: String,
    origin_message: Option<Id>,
}

impl TurnMirror {
    fn after(thread: &Thread, prompt_text: &str) -> Self {
        Self {
            earlier_messages: thread.messages.iter().map(|m| m.id).collect(),
            seen_approvals: thread.approvals.iter().map(|a| a.id).collect(),
            seen_prompts: thread.prompts.iter().map(|p| p.id).collect(),
            prompt_text: prompt_text.to_owned(),
            ..Self::default()
        }
    }

    fn diff(&mut self, thread: &Thread) -> Vec<TurnEvent> {
        let mut events = Vec::new();
        if self.origin_message.is_none() {
            self.origin_message = thread
                .messages
                .iter()
                .find(|m| {
                    m.role == Role::User
                        && !self.earlier_messages.contains(&m.id)
                        && m.text == self.prompt_text
                })
                .map(|m| m.id);
        }

        for message in &thread.messages {
            if self.earlier_messages.contains(&message.id) || message.role != Role::Assistant {
                continue;
            }
            let (sent_text, sent_reasoning) = self.sent_text.entry(message.id).or_default();
            if let Some(delta) = appended(sent_reasoning, &message.reasoning) {
                events.push(TurnEvent::ReasoningDelta {
                    message_id: message.id,
                    delta,
                });
            }
            if let Some(delta) = appended(sent_text, &message.text) {
                events.push(TurnEvent::TextDelta {
                    message_id: message.id,
                    delta,
                });
            }
            for call in &message.tool_calls {
                let key = format!("{}/{}", message.id, call.id);
                let prev = self.seen_calls.insert(key, call.state);
                match prev {
                    None => {
                        events.push(TurnEvent::ToolCall {
                            call_id: call.id.clone(),
                            message_id: message.id,
                            tool: call.tool.clone(),
                            arguments: parse_arguments(&call.arguments),
                            digest: call.digest.clone(),
                            state: call.state,
                        });
                        if call.state.is_final() {
                            events.push(tool_result_event(message.id, call));
                        }
                    }
                    Some(previous) if previous != call.state => {
                        if call.state.is_final() {
                            events.push(tool_result_event(message.id, call));
                        } else {
                            events.push(TurnEvent::ToolCall {
                                call_id: call.id.clone(),
                                message_id: message.id,
                                tool: call.tool.clone(),
                                arguments: parse_arguments(&call.arguments),
                                digest: call.digest.clone(),
                                state: call.state,
                            });
                        }
                    }
                    Some(_) => {}
                }
            }
        }

        for approval in &thread.approvals {
            if self.seen_approvals.insert(approval.id) {
                events.push(approval_required_event(approval));
            }
        }

        for prompt in &thread.prompts {
            if self.seen_prompts.insert(prompt.id) {
                events.push(prompt_required_event(prompt));
            }
        }

        events
    }
}

fn appended(sent: &mut String, current: &str) -> Option<String> {
    let delta = current.strip_prefix(sent.as_str())?;
    if delta.is_empty() {
        return None;
    }
    let owned = delta.to_owned();
    sent.push_str(&owned);
    Some(owned)
}

fn tool_result_event(message_id: Id, call: &ToolCall) -> TurnEvent {
    let output = call.output.clone().map(bound_output);
    let error = call.error.as_ref().map(StructuredError::from_report);
    TurnEvent::ToolResult {
        call_id: call.id.clone(),
        message_id,
        tool: call.tool.clone(),
        state: call.state,
        output,
        error,
    }
}

fn approval_required_event(approval: &ApprovalRequest) -> TurnEvent {
    TurnEvent::ApprovalRequired {
        approval_id: approval.id,
        message_id: approval.message,
        call_id: approval.call.clone(),
        tool: approval.tool.clone(),
        arguments: parse_arguments(&approval.arguments),
        digest: approval.digest.clone(),
        capabilities: approval.capabilities.iter().copied().collect(),
        requested_at: approval.requested_at,
    }
}

fn prompt_required_event(prompt: &UserPrompt) -> TurnEvent {
    TurnEvent::PromptRequired {
        prompt_id: prompt.id,
        call_id: prompt.call.clone(),
        question: prompt.question.clone(),
        choices: prompt.choices.clone(),
        other: prompt.other,
        requested_at: prompt.requested_at,
    }
}

fn bound_output(mut text: String) -> String {
    if text.len() > MAX_TOOL_OUTPUT_BYTES {
        let mut end = MAX_TOOL_OUTPUT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[output truncated]");
    }
    text
}
