//! Opt-in Antigravity Connect HTTP+JSON compatibility listener (GW-030–GW-035).
//!
//! [`GatewayCompatBackend`] implements [`CompatBackend`] with nothing but
//! ordinary gateway [`Command`]s, so every compatibility request meets the same
//! policy as any other client: it can list, create, annotate and delete
//! conversations and inspect extensions, MCP servers and managed processes, and
//! it cannot approve, grant, unlock, restart or read a secret. Conversations
//! start in chat mode with no subagent models, and a model is resolved only
//! against the gateway's live, unexpired provider catalogs (GW-035).
//!
//! The router is mounted beside the web bridge by [`mount`] and only when the
//! user passed `--compat-antigravity`; a sealed environment's profile is refused
//! on every request (GW-034, ENV-007).
use super::{Web, access::Access};
use crate::error::Classified;
use a206_antigravity_compat::{
    CatalogModel, CompatBackend, CompatConfig, ConnectCode, ConversationPatch,
    CreateConversationParams, ErrorCauseDetail, HealthStatus, ListConversationsParams,
    ListConversationsResult, LogChunkStream, SecurityConfigError, UpdateConversationParams,
    build_router,
    error::error_kind_name,
    proto::{
        ConversationError, ConversationMetadata, ConversationState, GetSidecarEventsResponse,
        GetSidecarLogsRequest, McpServerConnectionStatus, McpServerDescriptor, PluginDescriptor,
        PluginKind, PluginSource, SidecarDescriptor, SidecarEvent, SidecarKind, SidecarLogChunk,
        SidecarLogFile, SidecarStatus,
    },
};
use a206_core::{
    Capability, Clearable, Command, ErrorKind, ErrorReport, Event, EventKind, GatewayInfo, Id,
    JoshuaRunState, McpServerState, Mode, Reply, RunState, Snapshot, Thread, ThreadListFilter,
    ThreadSummary,
    threads::{self, ThreadAnnotationError},
};
use async_trait::async_trait;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, header},
    middleware::Next,
    response::Response,
};
use std::{
    collections::VecDeque,
    future::Future,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tower::ServiceExt;

/// Title of a conversation created without one.
const DEFAULT_TITLE: &str = "New conversation";
/// Most conversation pages read while looking for one conversation.
const MAX_SCAN_PAGES: usize = 1024;
/// Journal events the gateway returns per `Events` call.
const EVENT_BATCH: usize = 512;
/// Maximum events retained by the gateway store (`crates/runtime/src/store.rs`).
const RETAINED_EVENTS: u64 = 10_000;
/// Batches read while walking the full retained journal window (20 * 512 >= 10,000).
const MAX_EVENT_BATCHES: usize = 20;
/// Most lines one `GetSidecarLogs` request returns before it follows.
const MAX_TAIL_LINES: u32 = 1_000;
/// Lines returned when the request names no tail length.
const DEFAULT_TAIL_LINES: u32 = 100;
/// Longest log line or error text sent to a client, in characters.
const MAX_TEXT: usize = 2_048;
/// How long a followed log stays open before the client must reconnect.
const MAX_FOLLOW: Duration = Duration::from_secs(10 * 60);
/// The journal as a sidecar log file.
const JOURNAL_LOG: &str = "journal.log";
/// A Joshua instance's install and update output as a sidecar log file.
const DEPLOY_LOG: &str = "deploy.log";
/// Sidecar id of the gateway process itself.
const GATEWAY_SIDECAR: &str = "gateway";

/// Why a compatibility request could not be translated into gateway commands.
#[derive(Debug, thiserror::Error)]
pub enum CompatBackendError {
    #[error("conversation id is not valid")]
    ConversationId(#[source] uuid::Error),
    #[error("conversation {id} does not exist")]
    ConversationNotFound { id: Id },
    #[error(
        "binding a conversation to workspace folders is not offered here; open the folder as a project in Agent 206"
    )]
    WorkspaceBinding,
    #[error("a prompt needs an explicit model_alias; the gateway never chooses a model for you")]
    PromptNeedsModel,
    #[error("the conversation is not valid")]
    Annotation(#[from] ThreadAnnotationError),
    #[error("the gateway returned an unexpected reply to {command}")]
    UnexpectedReply { command: &'static str },
    #[error("sidecar {id:?} does not exist")]
    SidecarNotFound { id: String },
    #[error("sidecar has no log file named {name:?}")]
    LogFileNotFound { name: String },
    #[error("only {JOURNAL_LOG} can be followed")]
    FollowUnsupported,
    #[error("MCP server {name:?} is not configured")]
    McpServerNotFound { name: String },
    #[error("conversation creation task stopped before finishing")]
    CreateTaskStopped,
}
impl Classified for CompatBackendError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::ConversationId(_)
            | Self::WorkspaceBinding
            | Self::PromptNeedsModel
            | Self::Annotation(_)
            | Self::FollowUnsupported => ErrorKind::InvalidRequest,
            Self::ConversationNotFound { .. }
            | Self::SidecarNotFound { .. }
            | Self::LogFileNotFound { .. }
            | Self::McpServerNotFound { .. } => ErrorKind::NotFound,
            Self::UnexpectedReply { .. } => ErrorKind::Protocol,
            Self::CreateTaskStopped => ErrorKind::Internal,
        })
    }
}
fn failure(error: CompatBackendError) -> ErrorReport {
    crate::error::report(&error)
}

/// Where compatibility requests send their gateway commands: the web bridge's
/// controller in the application, or an in-process gateway.
pub trait Commands: Clone + Send + Sync + 'static {
    /// Run one command; a refusal by the gateway is the `Err`.
    fn call(&self, command: Command) -> impl Future<Output = Result<Reply, ErrorReport>> + Send;
}
impl Commands for crate::gateway::Gateway {
    async fn call(&self, command: Command) -> Result<Reply, ErrorReport> {
        // On the heap: the gateway's request future is large.
        let response = Box::pin(self.request(a206_protocol::Request {
            id: uuid::Uuid::new_v4(),
            body: command,
        }))
        .await;
        response.body.into_result()
    }
}
impl Commands for Web {
    async fn call(&self, command: Command) -> Result<Reply, ErrorReport> {
        let operation = command.name();
        let id = uuid::Uuid::new_v4();
        let Some(client) = self.client() else {
            return Err(crate::error::correlated(
                operation,
                id,
                &crate::connection::ConnectionError::NotConfigured,
            ));
        };
        match client.call_with_id(id, command).await {
            Ok(reply) => reply.into_result(),
            Err(error) => Err(crate::error::correlated(operation, id, &error)),
        }
    }
}

/// Serves the compatibility API from gateway commands.
#[derive(Clone)]
pub struct GatewayCompatBackend<C> {
    commands: C,
    root: PathBuf,
    /// Browser sign-ins of an HTTPS listener; `None` on loopback.
    sessions: Option<Arc<Access>>,
    start_grace: Duration,
    follow_interval: Duration,
}
impl<C: Commands> GatewayCompatBackend<C> {
    /// A backend for the loopback listener, where a CSRF/bearer token proves
    /// the caller and no remote session exists. `root` is the profile whose
    /// sealed-environment marker (ENV-007) is checked on every request.
    pub fn new(commands: C, root: PathBuf) -> Self {
        Self {
            commands,
            root,
            sessions: None,
            start_grace: Duration::from_millis(750),
            follow_interval: Duration::from_secs(1),
        }
    }
    /// How long `CreateConversation` waits for a started run to refuse before
    /// it reports the conversation as created and lets the run continue.
    pub fn with_start_grace(mut self, grace: Duration) -> Self {
        self.start_grace = grace;
        self
    }
    /// How often a followed log reads the journal again.
    pub fn with_follow_interval(mut self, interval: Duration) -> Self {
        self.follow_interval = interval;
        self
    }
    fn with_sessions(mut self, access: Arc<Access>) -> Self {
        self.sessions = Some(access);
        self
    }

    async fn snapshot(&self) -> Result<Snapshot, ErrorReport> {
        match self.commands.call(Command::Snapshot).await? {
            Reply::Snapshot(snapshot) => Ok(*snapshot),
            _ => Err(unexpected("snapshot")),
        }
    }
    async fn gateway_info(&self) -> Result<GatewayInfo, ErrorReport> {
        match self.commands.call(Command::GatewayStatus).await? {
            Reply::Gateway(info) => Ok(info),
            _ => Err(unexpected("gateway_status")),
        }
    }
    async fn full_thread(&self, command: Command) -> Result<Thread, ErrorReport> {
        let name = command.name();
        match self.commands.call(command).await? {
            Reply::Thread(thread) => Ok(*thread),
            _ => Err(unexpected(name)),
        }
    }
    async fn page(
        &self,
        cursor: Option<String>,
        limit: u32,
        filter: ThreadListFilter,
    ) -> Result<a206_core::ThreadPage, ErrorReport> {
        match self
            .commands
            .call(Command::ListThreads {
                cursor,
                limit,
                filter,
            })
            .await?
        {
            Reply::ThreadPage(page) => Ok(page),
            _ => Err(unexpected("list_threads")),
        }
    }
    async fn conversation(&self, id: Id) -> Result<ThreadSummary, ErrorReport> {
        conversation_in(&self.commands, id).await
    }

    async fn sidecars(&self) -> Result<(Snapshot, GatewayInfo), ErrorReport> {
        Ok((self.snapshot().await?, self.gateway_info().await?))
    }
    async fn sidecar_exists(&self, target: &SidecarRef) -> Result<bool, ErrorReport> {
        Ok(match target {
            SidecarRef::Gateway => true,
            SidecarRef::Joshua(joshua) => self.snapshot().await?.joshua_instance(*joshua).is_some(),
            SidecarRef::Mcp(name) => self
                .snapshot()
                .await?
                .mcp_servers
                .iter()
                .any(|server| &server.name == name),
        })
    }
    async fn require_sidecar(&self, id: &str) -> Result<SidecarRef, ErrorReport> {
        let target = SidecarRef::parse(id);
        let known = match &target {
            Some(target) => self.sidecar_exists(target).await?,
            None => false,
        };
        match target {
            Some(target) if known => Ok(target),
            _ => Err(failure(CompatBackendError::SidecarNotFound {
                id: bounded(id),
            })),
        }
    }
    /// Journal events of `target` after `after`, at most `want`, and the
    /// cursor to continue from (the last event read, not the last returned).
    async fn scan(
        &self,
        target: &SidecarRef,
        after: u64,
        want: usize,
    ) -> Result<Scan, ErrorReport> {
        scan_events(&self.commands, target, after, want).await
    }
    /// Journal events of `target` across the full retained window (up to
    /// [`RETAINED_EVENTS`] entries), capped at `want` matches. Retries once if
    /// the journal rolls past the computed start cursor between `Snapshot` and
    /// the first `Events` call.
    async fn scan_retained(
        &self,
        target: &SidecarRef,
        want: usize,
    ) -> Result<(u64, Scan), ErrorReport> {
        let after = self
            .snapshot()
            .await?
            .last_event
            .saturating_sub(RETAINED_EVENTS);
        match self.scan(target, after, want).await {
            Ok(scan) => Ok((after, scan)),
            Err(report) if report.kind == ErrorKind::Conflict && after > 0 => {
                let refreshed = self
                    .snapshot()
                    .await?
                    .last_event
                    .saturating_sub(RETAINED_EVENTS);
                if refreshed <= after {
                    return Err(report);
                }
                let scan = self.scan(target, refreshed, want).await?;
                Ok((refreshed, scan))
            }
            Err(report) => Err(report),
        }
    }
}

/// Outcome of reconciling a newly created conversation before rolling it back.
enum RollbackOutcome {
    /// Gateway confirmed the conversation is empty, idle, and error-free;
    /// removal was attempted.
    Deleted,
    /// Gateway confirmed the conversation already has messages, a non-idle
    /// state, or a run error; it was preserved.
    Preserved {
        metadata: Box<ConversationMetadata>,
        /// True when the reconciled conversation has saved messages and a
        /// terminal run state (`Complete`, `Failed`, or `Cancelled`).
        settled_with_messages: bool,
    },
    /// Gateway confirmed the conversation no longer exists.
    Gone,
    /// Gateway state could not be read reliably; failed safe by preserving the
    /// conversation.
    Unknown,
}

/// Whether a failed `Send` report represents an ambiguous transport or reply
/// loss where the gateway may still have committed a terminal run outcome,
/// rather than an explicit gateway execution or storage error.
fn is_ambiguous_transport_error(report: &ErrorReport) -> bool {
    matches!(report.kind, ErrorKind::Unavailable)
}

/// Remove a conversation created by a request that failed or timed out only
/// after the gateway authoritatively confirms nothing was admitted to it.
async fn rollback<C: Commands>(commands: &C, thread: Id) -> RollbackOutcome {
    let snapshot = match commands.call(Command::Snapshot).await {
        Ok(Reply::Snapshot(snapshot)) => snapshot,
        Ok(_) => {
            tracing::warn!(
                thread = %thread,
                "preserving conversation after compatibility failure: gateway returned an unexpected reply to snapshot"
            );
            return RollbackOutcome::Unknown;
        }
        Err(report) => {
            tracing::warn!(
                thread = %thread,
                error = &report as &dyn std::error::Error,
                "preserving conversation after compatibility failure: could not verify whether a prompt was admitted"
            );
            return RollbackOutcome::Unknown;
        }
    };
    let Some(current) = snapshot.thread(thread) else {
        return RollbackOutcome::Gone;
    };
    if !current.messages.is_empty() || current.state != RunState::Idle || current.error.is_some() {
        tracing::info!(
            thread = %thread,
            messages = current.messages.len(),
            state = ?current.state,
            has_error = current.error.is_some(),
            "preserving conversation after compatibility failure: prompt was already admitted"
        );
        return RollbackOutcome::Preserved {
            metadata: Box::new(conversation_from_thread(current)),
            settled_with_messages: !current.messages.is_empty()
                && matches!(
                    current.state,
                    RunState::Complete | RunState::Failed | RunState::Cancelled
                ),
        };
    }
    if let Err(report) = commands.call(Command::DeleteThread { thread }).await {
        tracing::warn!(
            thread = %thread,
            error = &report as &dyn std::error::Error,
            "could not remove a conversation created by a refused compatibility request"
        );
    }
    RollbackOutcome::Deleted
}

async fn thread_reply<C: Commands>(commands: &C, command: Command) -> Result<Thread, ErrorReport> {
    let name = command.name();
    match commands.call(command).await? {
        Reply::Thread(thread) => Ok(*thread),
        _ => Err(unexpected(name)),
    }
}

async fn conversation_in<C: Commands>(commands: &C, id: Id) -> Result<ThreadSummary, ErrorReport> {
    let mut cursor = None;
    for _ in 0..MAX_SCAN_PAGES {
        let page = match commands
            .call(Command::ListThreads {
                cursor: cursor.clone(),
                limit: a206_core::MAX_THREAD_LIST_LIMIT,
                filter: ThreadListFilter::default(),
            })
            .await?
        {
            Reply::ThreadPage(page) => page,
            _ => return Err(unexpected("list_threads")),
        };
        if let Some(found) = page.items.into_iter().find(|item| item.id == id) {
            return Ok(found);
        }
        match page.next_cursor {
            Some(next) if cursor.as_ref() != Some(&next) => cursor = Some(next),
            _ => break,
        }
    }
    Err(failure(CompatBackendError::ConversationNotFound { id }))
}

/// Send a reply to the request task; a closed receiver means the caller
/// already timed out or disconnected (and rollback ran before this point when
/// nothing was admitted).
fn deliver_reply(
    tx: tokio::sync::oneshot::Sender<Result<ConversationMetadata, ErrorReport>>,
    result: Result<ConversationMetadata, ErrorReport>,
) {
    if tx.send(result).is_err() {
        tracing::debug!("compatibility create caller disconnected before receiving reply");
    }
}

/// Run create -> configure -> annotate -> optional prompt inside a dedicated
/// task so dropping the request future (e.g. Connect timeout middleware) still
/// rolls back any pre-admission partial conversation to completion.
async fn create_conversation_task<C: Commands>(
    commands: C,
    title: String,
    params: CreateConversationParams,
    start_grace: Duration,
    mut tx: tokio::sync::oneshot::Sender<Result<ConversationMetadata, ErrorReport>>,
) {
    let created = match thread_reply(
        &commands,
        Command::CreateThread {
            title,
            mode: Mode::Chat,
        },
    )
    .await
    {
        Ok(thread) => thread,
        Err(report) => {
            deliver_reply(tx, Err(report));
            return;
        }
    };
    let id = created.id;
    let mut latest = created;

    if tx.is_closed() {
        let _ = rollback(&commands, id).await;
        return;
    }

    if let Some(model) = params.model {
        let configure = thread_reply(
            &commands,
            Command::ConfigureThread {
                id,
                mode: Mode::Chat,
                model: Some(model),
                subagent_models: Default::default(),
            },
        );
        let result = tokio::select! {
            res = configure => res,
            () = tx.closed() => {
                let _ = rollback(&commands, id).await;
                return;
            }
        };
        match result {
            Ok(thread) => latest = thread,
            Err(report) => {
                let _ = rollback(&commands, id).await;
                deliver_reply(tx, Err(report));
                return;
            }
        }
    }

    if !params.tags.is_empty() || params.group_id.is_some() {
        let annotate = thread_reply(
            &commands,
            Command::UpdateThreadAnnotations {
                thread: id,
                title: None,
                archived: None,
                starred: None,
                tags: (!params.tags.is_empty()).then_some(params.tags),
                group_id: params.group_id.map_or(Clearable::Unchanged, Clearable::Set),
            },
        );
        let result = tokio::select! {
            res = annotate => res,
            () = tx.closed() => {
                let _ = rollback(&commands, id).await;
                return;
            }
        };
        match result {
            Ok(thread) => latest = thread,
            Err(report) => {
                let _ = rollback(&commands, id).await;
                deliver_reply(tx, Err(report));
                return;
            }
        }
    }

    if let Some(text) = params.prompt {
        if tx.is_closed() {
            let _ = rollback(&commands, id).await;
            return;
        }
        let run_commands = commands.clone();
        let mut run = tokio::spawn(async move {
            let result = run_commands
                .call(Command::Send {
                    thread: id,
                    text,
                    attachments: vec![],
                    images: vec![],
                })
                .await;
            if let Err(report) = &result {
                tracing::warn!(
                    thread = %id,
                    error = report as &dyn std::error::Error,
                    "compatibility run ended with an error"
                );
            }
            result
        });
        tokio::select! {
            finished = &mut run => match finished {
                Ok(Ok(Reply::Thread(thread))) => {
                    // The prompt was admitted (even if the run ended in Failed);
                    // keep the conversation and expose its state and redacted error.
                    deliver_reply(tx, Ok(conversation_from_thread(&thread)));
                }
                Ok(Ok(_)) => {
                    tracing::warn!(
                        thread = %id,
                        "compatibility send returned an unexpected reply after admitting prompt"
                    );
                    deliver_reply(tx, Ok(conversation_from_thread(&latest)));
                }
                Ok(Err(report)) => match rollback(&commands, id).await {
                    // Only treat an ambiguous transport failure as succeeded
                    // when reconciliation confirms the admitted run reached a
                    // terminal state with messages saved. Explicit gateway
                    // errors (e.g. Storage) still preserve the conversation,
                    // but propagate the error instead of masking it as HTTP 200.
                    RollbackOutcome::Preserved {
                        metadata,
                        settled_with_messages: true,
                    } if is_ambiguous_transport_error(&report) => {
                        deliver_reply(tx, Ok(*metadata));
                    }
                    RollbackOutcome::Preserved { .. }
                    | RollbackOutcome::Deleted
                    | RollbackOutcome::Gone
                    | RollbackOutcome::Unknown => {
                        deliver_reply(tx, Err(report));
                    }
                },
                Err(error) => {
                    // The task panicked; the gateway's own state shows the run.
                    tracing::warn!(
                        thread = %id,
                        error = &error as &dyn std::error::Error,
                        "compatibility run task failed"
                    );
                    deliver_reply(tx, Ok(conversation_from_thread(&latest)));
                }
            },
            // Detached on purpose: the run outlives this request.
            () = tokio::time::sleep(start_grace) => {
                deliver_reply(tx, Ok(conversation_from_thread(&latest)));
            }
            () = tx.closed() => {
                // Caller timed out while `Send` was in flight. Roll back only if
                // `Send` failed and the gateway authoritatively confirms nothing
                // was admitted to the conversation.
                match run.await {
                    Ok(Err(_)) => {
                        let _ = rollback(&commands, id).await;
                    }
                    Ok(Ok(_)) => {}
                    Err(error) => {
                        tracing::warn!(
                            thread = %id,
                            error = &error as &dyn std::error::Error,
                            "compatibility run task failed after caller timed out"
                        );
                    }
                }
            }
        }
        return;
    }

    if tx.is_closed() {
        let _ = rollback(&commands, id).await;
        return;
    }
    let meta = conversation_from_thread(&latest);
    if tx.send(Ok(meta)).is_err() {
        let _ = rollback(&commands, id).await;
    }
}

/// A managed process the sidecar endpoints describe.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SidecarRef {
    Gateway,
    Joshua(Id),
    Mcp(String),
}
impl SidecarRef {
    fn parse(id: &str) -> Option<Self> {
        if id == GATEWAY_SIDECAR {
            return Some(Self::Gateway);
        }
        if let Some(rest) = id.strip_prefix("joshua:") {
            return rest.parse().ok().map(Self::Joshua);
        }
        id.strip_prefix("mcp:")
            .filter(|name| !name.is_empty())
            .map(|name| Self::Mcp(name.to_owned()))
    }
    fn id(&self) -> String {
        match self {
            Self::Gateway => GATEWAY_SIDECAR.to_owned(),
            Self::Joshua(id) => format!("joshua:{id}"),
            Self::Mcp(name) => format!("mcp:{name}"),
        }
    }
    /// The journal's account of this process, if the event concerns it.
    fn describe(&self, kind: &EventKind) -> Option<(&'static str, &'static str)> {
        match (self, kind) {
            (Self::Gateway, EventKind::SettingsChanged) => {
                Some(("settings_changed", "Gateway settings changed"))
            }
            (Self::Gateway, EventKind::CatalogChanged { .. }) => {
                Some(("catalog_changed", "Provider model catalog refreshed"))
            }
            (Self::Gateway, EventKind::ExtensionChanged { .. }) => {
                Some(("extension_changed", "Extension state or grants changed"))
            }
            (Self::Gateway, EventKind::MessengerChanged { .. }) => {
                Some(("messenger_changed", "Messenger integration changed"))
            }
            (Self::Gateway, EventKind::GraphChanged { .. }) => {
                Some(("graph_changed", "Decision graph changed"))
            }
            (Self::Mcp(name), EventKind::McpServerChanged { name: changed }) if name == changed => {
                Some((
                    "mcp_server_changed",
                    "MCP server state or tool catalog changed",
                ))
            }
            (Self::Joshua(id), EventKind::JoshuaChanged { id: changed }) if id == changed => {
                Some((
                    "joshua_changed",
                    "Joshua instance configuration, state or models changed",
                ))
            }
            (Self::Joshua(id), EventKind::JoshuaRemoved { id: removed }) if id == removed => {
                Some(("joshua_removed", "Joshua instance was removed"))
            }
            _ => None,
        }
    }
}

struct Scan {
    events: Vec<(Event, &'static str, &'static str)>,
    cursor: u64,
}
async fn scan_events<C: Commands>(
    commands: &C,
    target: &SidecarRef,
    after: u64,
    want: usize,
) -> Result<Scan, ErrorReport> {
    let mut scan = Scan {
        events: Vec::new(),
        cursor: after,
    };
    for _ in 0..MAX_EVENT_BATCHES {
        let batch = match commands
            .call(Command::Events { after: scan.cursor })
            .await?
        {
            Reply::Events(events) => events,
            _ => return Err(unexpected("events")),
        };
        let full = batch.len() >= EVENT_BATCH;
        for event in batch {
            scan.cursor = event.sequence;
            if let Some((kind, message)) = target.describe(&event.kind) {
                scan.events.push((event, kind, message));
                if scan.events.len() >= want {
                    return Ok(scan);
                }
            }
        }
        if !full {
            break;
        }
    }
    Ok(scan)
}
fn event_line(event: &Event, kind: &str, message: &str) -> String {
    format!("{} {kind} {message}", event.sequence)
}
fn chunk(
    sidecar: &SidecarRef,
    seq: u64,
    at_seconds: u64,
    stream: &str,
    line: String,
) -> SidecarLogChunk {
    SidecarLogChunk {
        sidecar_id: sidecar.id(),
        seq,
        timestamp_ms: at_seconds.saturating_mul(1000),
        stream: stream.to_owned(),
        line,
    }
}

fn unexpected(command: &'static str) -> ErrorReport {
    failure(CompatBackendError::UnexpectedReply { command })
}
fn bounded(text: &str) -> String {
    match a206_leak_scan::redact(text) {
        Some(redacted) => redacted.text.chars().take(MAX_TEXT).collect(),
        None => text.chars().take(MAX_TEXT).collect(),
    }
}
fn failure_text(report: &ErrorReport) -> String {
    bounded(&format!("{}: {}", report.kind.label(), report.message))
}
fn seconds_to_ms(seconds: u64) -> u64 {
    seconds.saturating_mul(1000)
}
fn parse_id(raw: &str) -> Result<Id, ErrorReport> {
    raw.trim()
        .parse()
        .map_err(|error| failure(CompatBackendError::ConversationId(error)))
}
fn capability_name(capability: Capability) -> String {
    // A unit variant always serializes to its snake_case name; the fallback
    // only keeps a future non-string form visible instead of dropping it.
    match serde_json::to_value(capability) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{capability:?}"),
    }
}
fn conversation_error(report: &ErrorReport) -> ConversationError {
    ConversationError {
        code: ConnectCode::from_error_kind(report.kind),
        kind: error_kind_name(report.kind).to_owned(),
        message: bounded(&report.message),
        correlation_id: report.correlation.map(|id| id.to_string()),
        causes: report
            .causes()
            .map(|cause| ErrorCauseDetail {
                kind: error_kind_name(cause.kind).to_owned(),
                message: bounded(&cause.message),
            })
            .collect(),
    }
}
fn conversation(
    summary: &ThreadSummary,
    last_error: Option<ConversationError>,
) -> ConversationMetadata {
    let annotations = &summary.annotations;
    ConversationMetadata {
        id: summary.id.to_string(),
        title: summary.title.clone(),
        state: if annotations.archived {
            ConversationState::Archived
        } else {
            ConversationState::Active
        },
        archived: annotations.archived,
        starred: annotations.starred,
        tags: annotations.tags.clone(),
        group_id: annotations.group_id.clone(),
        // A conversation's project root is not a workspace binding the caller
        // chose, and listing it would need the whole snapshot per request.
        workspace_uris: Vec::new(),
        created_at_ms: seconds_to_ms(summary.created_at),
        updated_at_ms: seconds_to_ms(summary.updated_at),
        run_state: summary.state.clone().into(),
        last_error,
    }
}
fn conversation_from_thread(thread: &Thread) -> ConversationMetadata {
    let summary = ThreadSummary::from_thread(thread);
    let last_error = thread.error.as_ref().map(conversation_error);
    conversation(&summary, last_error)
}
fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[async_trait]
impl<C: Commands> CompatBackend for GatewayCompatBackend<C> {
    async fn is_sealed_environment(&self) -> bool {
        match tokio::fs::try_exists(self.root.join(a206_broker::ENVIRONMENT_MARKER)).await {
            Ok(sealed) => sealed,
            Err(error) => {
                // Refuse when the marker cannot be read: serving a sealed
                // environment by mistake is the worse failure.
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "could not check for a sealed environment; refusing compatibility requests"
                );
                true
            }
        }
    }

    async fn health(&self) -> Result<HealthStatus, ErrorReport> {
        let gateway_ready = match self.gateway_info().await {
            // A running process is not a ready gateway: require both open work
            // admission and an active, broker-verified vault pairing.
            Ok(info) => info.accepting_work == Some(true) && info.vault_paired == Some(true),
            Err(report) => {
                // The probe reports readiness; the cause stays in the log.
                tracing::warn!(
                    error = &report as &dyn std::error::Error,
                    "compatibility health check could not reach the gateway"
                );
                false
            }
        };
        Ok(HealthStatus {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            gateway_ready,
        })
    }

    async fn verify_remote_session(&self, bearer_token: &str) -> Result<bool, ErrorReport> {
        Ok(self
            .sessions
            .as_ref()
            .is_some_and(|access| access.session_valid(bearer_token, Instant::now())))
    }

    async fn list_models(&self) -> Result<Vec<CatalogModel>, ErrorReport> {
        let snapshot = self.snapshot().await?;
        let now = now_seconds();
        Ok(snapshot
            .catalogs
            .iter()
            .filter(|catalog| !catalog.stale(now))
            .flat_map(|catalog| &catalog.models)
            .map(|model| CatalogModel {
                key: model.key.clone(),
                display_name: model.name.clone(),
                aliases: Vec::new(),
            })
            .collect())
    }

    async fn create_conversation(
        &self,
        params: CreateConversationParams,
    ) -> Result<ConversationMetadata, ErrorReport> {
        if !params.workspace_uris.is_empty() {
            return Err(failure(CompatBackendError::WorkspaceBinding));
        }
        if params.prompt.is_some() && params.model.is_none() {
            return Err(failure(CompatBackendError::PromptNeedsModel));
        }
        let title = params.title.clone().unwrap_or_else(|| DEFAULT_TITLE.into());
        // Everything the gateway would refuse later is refused before a
        // conversation exists.
        threads::validate_title(&title).map_err(|e| failure(e.into()))?;
        threads::validate_tags(&params.tags).map_err(|e| failure(e.into()))?;
        threads::validate_group_id(params.group_id.as_deref()).map_err(|e| failure(e.into()))?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(create_conversation_task(
            self.commands.clone(),
            title,
            params,
            self.start_grace,
            tx,
        ));
        rx.await
            .map_err(|_| failure(CompatBackendError::CreateTaskStopped))?
    }

    async fn list_conversations(
        &self,
        params: ListConversationsParams,
    ) -> Result<ListConversationsResult, ErrorReport> {
        let page = self
            .page(
                params.page_token,
                params.page_size,
                ThreadListFilter {
                    archived: (!params.include_archived).then_some(false),
                    starred: params.starred_only.then_some(true),
                    tag: params.tag,
                    group_id: params.group_id,
                    project_id: None,
                },
            )
            .await?;
        let snapshot = if page.items.iter().any(|item| item.state == RunState::Failed) {
            Some(self.snapshot().await?)
        } else {
            None
        };
        Ok(ListConversationsResult {
            conversations: page
                .items
                .iter()
                .map(|summary| {
                    let last_error = if summary.state == RunState::Failed {
                        snapshot
                            .as_ref()
                            .and_then(|snap| snap.thread(summary.id))
                            .and_then(|thread| thread.error.as_ref())
                            .map(conversation_error)
                    } else {
                        None
                    };
                    conversation(summary, last_error)
                })
                .collect(),
            next_page_token: page.next_cursor,
            total_size: page.total,
        })
    }

    async fn get_conversation(&self, id: &str) -> Result<ConversationMetadata, ErrorReport> {
        let summary = self.conversation(parse_id(id)?).await?;
        if summary.state == RunState::Failed
            && let Some(thread) = self.snapshot().await?.thread(summary.id)
        {
            return Ok(conversation_from_thread(thread));
        }
        Ok(conversation(&summary, None))
    }

    async fn update_conversation(
        &self,
        params: UpdateConversationParams,
    ) -> Result<ConversationMetadata, ErrorReport> {
        let thread = parse_id(&params.conversation_id)?;
        let ConversationPatch {
            title,
            archived,
            starred,
            tags,
            group_id,
        } = params.patch;
        let updated = self
            .full_thread(Command::UpdateThreadAnnotations {
                thread,
                title,
                archived,
                starred,
                tags,
                group_id: match group_id {
                    None => Clearable::Unchanged,
                    Some(None) => Clearable::Clear,
                    Some(Some(group)) => Clearable::Set(group),
                },
            })
            .await?;
        Ok(conversation_from_thread(&updated))
    }

    async fn delete_conversation(&self, id: &str) -> Result<(), ErrorReport> {
        match self
            .commands
            .call(Command::DeleteThread {
                thread: parse_id(id)?,
            })
            .await?
        {
            Reply::Ok => Ok(()),
            _ => Err(unexpected("delete_thread")),
        }
    }

    async fn get_all_plugins(
        &self,
        // Extensions, MCP servers and approved skills belong to the profile,
        // not to a workspace, so the folders do not narrow the list.
        _workspace_uris: &[String],
    ) -> Result<Vec<PluginDescriptor>, ErrorReport> {
        let snapshot = self.snapshot().await?;
        let skills = match self.commands.call(Command::Skills).await? {
            Reply::Skills(skills) => skills,
            _ => return Err(unexpected("skills")),
        };
        let mut plugins: Vec<PluginDescriptor> = snapshot
            .plugins
            .iter()
            .map(|plugin| PluginDescriptor {
                id: plugin.id.clone(),
                name: plugin.name.clone(),
                version: Some(plugin.version.clone()).filter(|v| !v.is_empty()),
                kind: PluginKind::Extension,
                source: match plugin.source {
                    a206_core::PluginSource::Bundled => PluginSource::Bundled,
                    a206_core::PluginSource::Installed { .. } => PluginSource::Installed,
                },
                enabled: plugin.enabled,
                description: Some(plugin.description.clone()).filter(|d| !d.is_empty()),
                // What the user granted, never what the manifest requested.
                capabilities: plugin
                    .granted
                    .iter()
                    .copied()
                    .map(capability_name)
                    .collect(),
            })
            .collect();
        plugins.extend(
            mcp_descriptors(&snapshot)
                .into_iter()
                .map(|server| PluginDescriptor {
                    id: format!("mcp:{}", server.name),
                    description: server.last_error.clone(),
                    capabilities: server.tools.clone(),
                    name: server.name,
                    version: None,
                    kind: PluginKind::McpServer,
                    source: PluginSource::Configured,
                    enabled: server.enabled,
                }),
        );
        // Only skills the user approved and that are unchanged since.
        plugins.extend(
            skills
                .into_iter()
                .filter(|skill| skill.enabled)
                .map(|skill| PluginDescriptor {
                    id: format!("skill:{}", skill.name),
                    name: skill.name,
                    version: None,
                    kind: PluginKind::Skill,
                    source: PluginSource::Installed,
                    enabled: true,
                    description: skill.description,
                    capabilities: Vec::new(),
                }),
        );
        Ok(plugins)
    }

    async fn refresh_mcp_servers(
        &self,
        server_name: Option<&str>,
    ) -> Result<Vec<McpServerDescriptor>, ErrorReport> {
        // The state the gateway reports now. Connecting or restarting a server
        // is a user operation with its own grants, never part of this API.
        let mut servers = mcp_descriptors(&self.snapshot().await?);
        if let Some(name) = server_name {
            servers.retain(|server| server.name == name);
            if servers.is_empty() {
                return Err(failure(CompatBackendError::McpServerNotFound {
                    name: bounded(name),
                }));
            }
        }
        Ok(servers)
    }

    async fn get_sidecars(&self) -> Result<Vec<SidecarDescriptor>, ErrorReport> {
        let (snapshot, info) = self.sidecars().await?;
        let mut sidecars = vec![SidecarDescriptor {
            sidecar_id: GATEWAY_SIDECAR.to_owned(),
            name: "Agent 206 gateway".to_owned(),
            kind: SidecarKind::ManagedProcess,
            enabled: true,
            status: SidecarStatus::Running,
            start_time_ms: Some(seconds_to_ms(
                now_seconds().saturating_sub(info.uptime_seconds),
            )),
            last_error: None,
            plugin_path: None,
        }];
        sidecars.extend(snapshot.joshua_instances.iter().map(|instance| {
            let (status, last_error) = match &instance.run_state {
                JoshuaRunState::Stopped => (SidecarStatus::Stopped, None),
                JoshuaRunState::Starting => (SidecarStatus::Starting, None),
                JoshuaRunState::Running { .. } => (SidecarStatus::Running, None),
                JoshuaRunState::Error { message } => {
                    (SidecarStatus::Failed, Some(bounded(message)))
                }
            };
            SidecarDescriptor {
                sidecar_id: SidecarRef::Joshua(instance.config.id).id(),
                name: instance.config.name.clone(),
                kind: SidecarKind::Joshua,
                enabled: true,
                status,
                start_time_ms: None,
                last_error,
                plugin_path: instance.binary_path.clone(),
            }
        }));
        sidecars.extend(
            mcp_descriptors(&snapshot)
                .into_iter()
                .map(|server| SidecarDescriptor {
                    sidecar_id: SidecarRef::Mcp(server.name.clone()).id(),
                    name: server.name,
                    kind: SidecarKind::McpServer,
                    enabled: server.enabled,
                    status: match server.status {
                        McpServerConnectionStatus::Connected => SidecarStatus::Running,
                        McpServerConnectionStatus::Connecting => SidecarStatus::Starting,
                        McpServerConnectionStatus::Error => SidecarStatus::Failed,
                        McpServerConnectionStatus::Disconnected
                        | McpServerConnectionStatus::Disabled => SidecarStatus::Stopped,
                    },
                    start_time_ms: None,
                    last_error: server.last_error,
                    plugin_path: None,
                }),
        );
        Ok(sidecars)
    }

    async fn get_sidecar_events(
        &self,
        sidecar_id: &str,
        since_cursor: Option<u64>,
        limit: u32,
    ) -> Result<GetSidecarEventsResponse, ErrorReport> {
        let Some(target) = SidecarRef::parse(sidecar_id) else {
            return Err(failure(CompatBackendError::SidecarNotFound {
                id: bounded(sidecar_id),
            }));
        };
        let want = usize::try_from(limit).unwrap_or(usize::MAX).max(1);
        let exists = self.sidecar_exists(&target).await?;
        let (after, scan) = if exists {
            match since_cursor {
                Some(cursor) => (cursor, self.scan(&target, cursor, want).await?),
                // No cursor: walk the full retained journal window.
                None => self.scan_retained(&target, want).await?,
            }
        } else if let (SidecarRef::Joshua(_), Some(cursor)) = (&target, since_cursor) {
            // A deleted Joshua instance is absent from the snapshot, yet its
            // retained `JoshuaRemoved` event is still replayable by cursor.
            let scan = self.scan(&target, cursor, want).await?;
            if scan.events.is_empty() {
                return Err(failure(CompatBackendError::SidecarNotFound {
                    id: bounded(sidecar_id),
                }));
            }
            (cursor, scan)
        } else {
            return Err(failure(CompatBackendError::SidecarNotFound {
                id: bounded(sidecar_id),
            }));
        };
        let next_cursor = (scan.cursor != after).then_some(scan.cursor);
        Ok(GetSidecarEventsResponse {
            events: scan
                .events
                .into_iter()
                .map(|(event, kind, message)| SidecarEvent {
                    cursor: event.sequence,
                    timestamp_ms: seconds_to_ms(event.at),
                    level: "info".to_owned(),
                    event_type: kind.to_owned(),
                    message: message.to_owned(),
                })
                .collect(),
            next_cursor,
        })
    }

    async fn list_sidecar_log_files(
        &self,
        sidecar_id: &str,
    ) -> Result<Vec<SidecarLogFile>, ErrorReport> {
        let target = self.require_sidecar(sidecar_id).await?;
        let mut files = Vec::new();
        let (_, scan) = self.scan_retained(&target, usize::MAX).await?;
        let journal: u64 = scan
            .events
            .iter()
            .map(|(event, kind, message)| event_line(event, kind, message).len() as u64 + 1)
            .sum();
        files.push(SidecarLogFile {
            name: JOURNAL_LOG.to_owned(),
            size_bytes: journal,
            modified_at_ms: scan
                .events
                .last()
                .map(|(event, ..)| seconds_to_ms(event.at)),
        });
        if let SidecarRef::Joshua(id) = &target {
            let snapshot = self.snapshot().await?;
            if let Some(instance) = snapshot.joshua_instance(*id) {
                files.push(SidecarLogFile {
                    name: DEPLOY_LOG.to_owned(),
                    size_bytes: instance
                        .deploy_log
                        .iter()
                        .map(|line| bounded(line).len() as u64 + 1)
                        .sum(),
                    modified_at_ms: None,
                });
            }
        }
        Ok(files)
    }

    async fn stream_sidecar_logs(
        &self,
        params: GetSidecarLogsRequest,
    ) -> Result<LogChunkStream, ErrorReport> {
        let target = self.require_sidecar(&params.sidecar_id).await?;
        let file = params.file_name.as_deref().unwrap_or(JOURNAL_LOG);
        let tail = usize::try_from(
            params
                .tail_lines
                .unwrap_or(DEFAULT_TAIL_LINES)
                .min(MAX_TAIL_LINES),
        )
        .unwrap_or(usize::MAX);
        match (file, &target) {
            (JOURNAL_LOG, _) => {
                let (_, scan) = self.scan_retained(&target, usize::MAX).await?;
                let skip = scan.events.len().saturating_sub(tail);
                let queue: VecDeque<SidecarLogChunk> = scan
                    .events
                    .into_iter()
                    .skip(skip)
                    .map(|(event, kind, message)| {
                        chunk(
                            &target,
                            event.sequence,
                            event.at,
                            "journal",
                            event_line(&event, kind, message),
                        )
                    })
                    .collect();
                if !params.follow {
                    return Ok(Box::pin(futures_util::stream::iter(
                        queue.into_iter().map(Ok),
                    )));
                }
                let follow = Follow {
                    commands: self.commands.clone(),
                    target,
                    cursor: scan.cursor,
                    queue,
                    deadline: Instant::now() + MAX_FOLLOW,
                    interval: self.follow_interval,
                    failed: false,
                };
                Ok(Box::pin(futures_util::stream::unfold(follow, Follow::next)))
            }
            (DEPLOY_LOG, SidecarRef::Joshua(id)) => {
                if params.follow {
                    return Err(failure(CompatBackendError::FollowUnsupported));
                }
                let snapshot = self.snapshot().await?;
                let lines: Vec<String> = snapshot
                    .joshua_instance(*id)
                    .map(|instance| instance.deploy_log.iter().map(|l| bounded(l)).collect())
                    .unwrap_or_default();
                let skip = lines.len().saturating_sub(tail);
                let chunks: Vec<_> = lines
                    .into_iter()
                    .enumerate()
                    .skip(skip)
                    // The deploy log carries no timestamps, so none is invented.
                    .map(|(index, line)| Ok(chunk(&target, index as u64 + 1, 0, "deploy", line)))
                    .collect();
                Ok(Box::pin(futures_util::stream::iter(chunks)))
            }
            _ => Err(failure(CompatBackendError::LogFileNotFound {
                name: bounded(file),
            })),
        }
    }
}

/// A followed journal: new events of one sidecar until the client leaves, the
/// gateway fails or [`MAX_FOLLOW`] passes.
struct Follow<C> {
    commands: C,
    target: SidecarRef,
    cursor: u64,
    queue: VecDeque<SidecarLogChunk>,
    deadline: Instant,
    interval: Duration,
    failed: bool,
}
impl<C: Commands> Follow<C> {
    async fn next(mut self) -> Option<(Result<SidecarLogChunk, ErrorReport>, Self)> {
        loop {
            if let Some(chunk) = self.queue.pop_front() {
                return Some((Ok(chunk), self));
            }
            if self.failed || Instant::now() >= self.deadline {
                return None;
            }
            match scan_events(&self.commands, &self.target, self.cursor, usize::MAX).await {
                Ok(scan) => {
                    self.cursor = scan.cursor;
                    for (event, kind, message) in scan.events {
                        let line = event_line(&event, kind, message);
                        self.queue.push_back(chunk(
                            &self.target,
                            event.sequence,
                            event.at,
                            "journal",
                            line,
                        ));
                    }
                    if self.queue.is_empty() {
                        tokio::time::sleep(self.interval).await;
                    }
                }
                Err(report) => {
                    self.failed = true;
                    return Some((Err(report), self));
                }
            }
        }
    }
}

fn mcp_descriptors(snapshot: &Snapshot) -> Vec<McpServerDescriptor> {
    snapshot
        .mcp_servers
        .iter()
        .map(|server| {
            let enabled = snapshot
                .settings
                .mcp_servers
                .iter()
                .any(|config| config.name == server.name && config.enabled);
            McpServerDescriptor {
                name: server.name.clone(),
                enabled,
                status: match (enabled, server.state) {
                    (false, _) => McpServerConnectionStatus::Disabled,
                    (true, McpServerState::Connected) => McpServerConnectionStatus::Connected,
                    (true, McpServerState::Connecting) => McpServerConnectionStatus::Connecting,
                    (true, McpServerState::Disconnected) => McpServerConnectionStatus::Disconnected,
                    (true, McpServerState::Failed) => McpServerConnectionStatus::Error,
                },
                tool_count: server.tools.len(),
                tools: server.tools.iter().map(|tool| tool.name.clone()).collect(),
                last_error: server.failure.as_ref().map(failure_text),
            }
        })
        .collect()
}

/// The Antigravity router for `backend`, validated against `config`.
pub fn router<C: Commands>(
    backend: GatewayCompatBackend<C>,
    config: CompatConfig,
) -> Result<Router, SecurityConfigError> {
    build_router(config, Arc::new(backend))
}

/// Mount the compatibility API on the web bridge's router. Its paths never
/// reach the bridge's own routes, host check or static files; the compatibility
/// router applies its own Host, Origin and token or session checks (GW-032,
/// GW-033).
pub(super) fn mount(
    app: Router,
    state: &Web,
    config: CompatConfig,
) -> Result<Router, SecurityConfigError> {
    let backend = GatewayCompatBackend::new(state.clone(), state.root.as_ref().clone())
        .with_sessions(state.access.clone());
    Ok(app.layer(axum::middleware::from_fn_with_state(
        router(backend, config)?,
        dispatch,
    )))
}

const SERVICES: [&str; 2] = [
    "/product.v1.ConversationService/",
    "/exa.language_server_pb.LanguageServerService/",
];
fn is_compat_path(path: &str) -> bool {
    path == "/healthz" || SERVICES.iter().any(|service| path.starts_with(service))
}
async fn dispatch(State(compat): State<Router>, request: Request, next: Next) -> Response {
    if !is_compat_path(request.uri().path()) {
        return next.run(request).await;
    }
    let mut response = compat
        .oneshot(request)
        .await
        .unwrap_or_else(|never| match never {});
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_ids_round_trip_and_reject_malformed_input() {
        let joshua = Id::new_v4();
        let name = uuid::Uuid::new_v4().simple().to_string();
        for target in [
            SidecarRef::Gateway,
            SidecarRef::Joshua(joshua),
            SidecarRef::Mcp(name),
        ] {
            assert_eq!(SidecarRef::parse(&target.id()), Some(target));
        }
        for bad in ["", "joshua:", "joshua:not-an-id", "mcp:", "other"] {
            assert_eq!(SidecarRef::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn events_belong_to_their_own_sidecar_only() {
        let id = Id::new_v4();
        let name = uuid::Uuid::new_v4().simple().to_string();
        let joshua = SidecarRef::Joshua(id);
        let mcp = SidecarRef::Mcp(name.clone());
        let changed = EventKind::JoshuaChanged { id };
        assert!(joshua.describe(&changed).is_some());
        assert!(
            SidecarRef::Joshua(Id::new_v4())
                .describe(&changed)
                .is_none()
        );
        assert!(mcp.describe(&changed).is_none());
        assert!(SidecarRef::Gateway.describe(&changed).is_none());
        assert!(
            mcp.describe(&EventKind::McpServerChanged { name })
                .is_some()
        );
        for gateway_event in [
            EventKind::SettingsChanged,
            EventKind::CatalogChanged { provider: id },
            EventKind::ExtensionChanged {
                id: uuid::Uuid::new_v4().simple().to_string(),
            },
            EventKind::MessengerChanged {
                name: uuid::Uuid::new_v4().simple().to_string(),
            },
            EventKind::GraphChanged {
                owner: a206_core::graphs::GraphOwner::Gateway,
                name: uuid::Uuid::new_v4().simple().to_string(),
            },
        ] {
            assert!(
                SidecarRef::Gateway.describe(&gateway_event).is_some(),
                "{gateway_event:?}"
            );
            assert!(joshua.describe(&gateway_event).is_none());
            assert!(mcp.describe(&gateway_event).is_none());
        }
    }

    #[test]
    fn only_the_compatibility_paths_are_dispatched() {
        for path in [
            "/healthz",
            "/product.v1.ConversationService/ListConversations",
            "/exa.language_server_pb.LanguageServerService/GetSidecars",
        ] {
            assert!(is_compat_path(path), "{path}");
        }
        for path in [
            "/",
            "/api/command",
            "/healthz/extra",
            "/product.v1.ConversationService",
        ] {
            assert!(!is_compat_path(path), "{path}");
        }
    }

    fn network_access(host: &str) -> Arc<Access> {
        Arc::new(Access::Network(super::super::access::Network {
            hosts: vec![host.to_owned()],
            root: std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()),
            sessions: Default::default(),
        }))
    }

    #[tokio::test]
    async fn an_https_listener_accepts_only_the_bridges_sign_in_sessions() {
        let root = tempfile::tempdir().unwrap();
        let host = format!("h{}.test:8443", uuid::Uuid::new_v4().simple());
        let access = network_access(&host);
        let Access::Network(network) = access.as_ref() else {
            unreachable!()
        };
        let session = network.sessions.lock().unwrap().start(Instant::now());
        let gateway = crate::gateway::Gateway::open(root.path()).unwrap();
        let backend = GatewayCompatBackend::new(gateway.clone(), root.path().into())
            .with_sessions(access.clone());
        assert!(backend.verify_remote_session(&session).await.unwrap());
        assert!(
            !backend
                .verify_remote_session(&uuid::Uuid::new_v4().simple().to_string())
                .await
                .unwrap()
        );
        network.sign_out(&session);
        assert!(!backend.verify_remote_session(&session).await.unwrap());
        // A loopback listener has no sessions, whatever its bearer is.
        let loopback = GatewayCompatBackend::new(gateway, root.path().into());
        assert!(!loopback.verify_remote_session(&session).await.unwrap());
    }

    #[tokio::test]
    async fn the_https_router_needs_a_session_bearer_and_never_plain_http() {
        let root = tempfile::tempdir().unwrap();
        let host = format!("h{}.test:8443", uuid::Uuid::new_v4().simple());
        let access = network_access(&host);
        let Access::Network(network) = access.as_ref() else {
            unreachable!()
        };
        let session = network.sessions.lock().unwrap().start(Instant::now());
        let backend = GatewayCompatBackend::new(
            crate::gateway::Gateway::open(root.path()).unwrap(),
            root.path().into(),
        )
        .with_sessions(access.clone());
        let addr: std::net::SocketAddr = "192.0.2.7:8443".parse().unwrap();
        // Plain HTTP off loopback, or no session check, is refused at startup.
        for (tls, sessions) in [(false, true), (true, false)] {
            assert!(CompatConfig::remote(addr, tls, vec![host.clone()], sessions).is_err());
        }
        let router = router(
            backend,
            CompatConfig::remote(addr, true, vec![host.clone()], true).unwrap(),
        )
        .unwrap();
        let get = |token: Option<String>| {
            let mut request = Request::builder().uri("/healthz").header("host", &host);
            if let Some(token) = token {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            router
                .clone()
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
        };
        let status = |response: Response| response.status();
        assert_eq!(
            status(get(Some(session)).await.unwrap_or_else(|n| match n {})),
            200
        );
        assert_eq!(status(get(None).await.unwrap_or_else(|n| match n {})), 401);
        let guess = uuid::Uuid::new_v4().simple().to_string();
        assert_eq!(
            status(get(Some(guess)).await.unwrap_or_else(|n| match n {})),
            401
        );
    }

    #[test]
    fn bounded_redacts_credential_shaped_text_before_truncating() {
        let secret = uuid::Uuid::new_v4().simple().to_string();
        let line = format!("failed auth: Bearer {secret} {}", "x".repeat(MAX_TEXT));
        let cleaned = bounded(&line);
        assert!(!cleaned.contains(&secret), "{cleaned}");
        assert!(cleaned.contains("[redacted bearer_token]"), "{cleaned}");
        assert!(cleaned.chars().count() <= MAX_TEXT);
    }

    #[test]
    fn conversation_error_redacts_message_and_causes() {
        let secret = uuid::Uuid::new_v4().simple().to_string();
        let correlation = uuid::Uuid::new_v4();
        let report = ErrorReport::new(
            ErrorKind::Provider,
            format!("upstream refused: Bearer {secret}"),
        )
        .with_correlation(correlation)
        .caused_by(ErrorReport::new(
            ErrorKind::Timeout,
            format!("token=Bearer {secret}"),
        ));
        let err = conversation_error(&report);
        assert_eq!(err.code, ConnectCode::Unavailable);
        assert_eq!(err.kind, "Provider");
        assert_eq!(err.correlation_id, Some(correlation.to_string()));
        assert!(!err.message.contains(&secret), "{err:?}");
        assert_eq!(err.causes.len(), 1);
        assert_eq!(err.causes[0].kind, "Timeout");
        assert!(!err.causes[0].message.contains(&secret), "{err:?}");
    }
}
