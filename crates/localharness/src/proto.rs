//! Wire protocol types (`protojson`) for `antigravity.localharness` (`INT-019`).
use crate::LocalHarnessError;
use a206_core::{
    ApprovalDecision, ApprovalMode, ApprovalRequest, Capability, ErrorKind, ErrorReport, Id, Mode,
    ModelInfo, ModelKey, RunState, TextAttachment, Thread, ToolCallState,
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Envelope for every client-to-bridge request.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WireRequest {
    pub id: String,
    #[serde(flatten)]
    pub request: HarnessRequest,
}

/// Supported `antigravity.localharness` RPC operations.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum HarnessRequest {
    Initialize(InitializeRequest),
    CreateSession(CreateSessionRequest),
    GetSession(GetSessionRequest),
    ListSessions(ListSessionsRequest),
    SendTurn(SendTurnRequest),
    CancelTurn(CancelTurnRequest),
    ResolveApproval(ResolveApprovalRequest),
    Shutdown(ShutdownRequest),
}

/// Decoded wire request or structured decode error preserving the request `id`.
#[derive(Debug)]
pub enum DecodedRequest {
    Ok(WireRequest),
    Invalid { id: String, error: StructuredError },
}

/// Parse a raw JSON payload into a [`WireRequest`].
///
/// Missing `params` on parameterless methods (`list_sessions`, `shutdown`) are
/// accepted as empty objects, and unknown method names yield a structured
/// `unknown_method` error preserving the caller's request `id`.
pub fn decode_request(bytes: &[u8]) -> Result<DecodedRequest, LocalHarnessError> {
    #[derive(Deserialize)]
    struct RawEnvelope {
        #[serde(default)]
        id: String,
        method: String,
        #[serde(default)]
        params: Option<serde_json::Value>,
    }

    let raw: RawEnvelope =
        serde_json::from_slice(bytes).map_err(LocalHarnessError::MalformedFrame)?;
    let params = raw
        .params
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));

    let parsed = match raw.method.as_str() {
        "initialize" | "Initialize" => {
            serde_json::from_value(params).map(HarnessRequest::Initialize)
        }
        "create_session" | "CreateSession" => {
            serde_json::from_value(params).map(HarnessRequest::CreateSession)
        }
        "get_session" | "GetSession" => {
            serde_json::from_value(params).map(HarnessRequest::GetSession)
        }
        "list_sessions" | "ListSessions" => {
            serde_json::from_value(params).map(HarnessRequest::ListSessions)
        }
        "send_turn" | "SendTurn" => serde_json::from_value(params).map(HarnessRequest::SendTurn),
        "cancel_turn" | "CancelTurn" => {
            serde_json::from_value(params).map(HarnessRequest::CancelTurn)
        }
        "resolve_approval" | "ResolveApproval" => {
            serde_json::from_value(params).map(HarnessRequest::ResolveApproval)
        }
        "shutdown" | "Shutdown" => serde_json::from_value(params).map(HarnessRequest::Shutdown),
        other => {
            return Ok(DecodedRequest::Invalid {
                id: raw.id,
                error: StructuredError::new(
                    "unknown_method",
                    format!("unknown localharness method \"{other}\""),
                ),
            });
        }
    };

    match parsed {
        Ok(request) => Ok(DecodedRequest::Ok(WireRequest {
            id: raw.id,
            request,
        })),
        Err(err) => Ok(DecodedRequest::Invalid {
            id: raw.id,
            error: StructuredError::new("invalid_params", err.to_string()),
        }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeRequest {
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSessionRequest {
    pub session_id: Id,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSessionsRequest {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SendTurnRequest {
    pub session_id: Id,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<TextAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelTurnRequest {
    pub session_id: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveApprovalRequest {
    pub session_id: Id,
    pub approval_id: Id,
    pub digest: String,
    pub decision: ApprovalDecision,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownRequest {}

/// Server-to-client message: either a correlated RPC response or a streamed event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireServerMessage {
    Response(WireResponse),
    Event(HarnessEvent),
}

/// Correlated RPC response for a single [`WireRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireResponse {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<HarnessResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<StructuredError>,
}

impl WireResponse {
    pub fn ok(id: String, result: HarnessResult) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: String, error: StructuredError) -> Self {
        Self {
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// Typed payload of a successful [`WireResponse`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HarnessResult {
    Initialize(InitializeResult),
    CreateSession(SessionSummary),
    GetSession(SessionDetail),
    ListSessions { sessions: Vec<SessionSummary> },
    SendTurn(SendTurnAccepted),
    CancelTurn(CancelTurnResult),
    ResolveApproval(ResolveApprovalResult),
    Shutdown { ok: bool },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerCapabilities {
    pub streaming: bool,
    pub approvals: bool,
    pub cancellation: bool,
    pub multi_session: bool,
    pub max_frame_bytes: usize,
}

/// Live model entry sourced from a provider's API catalog (never hardcoded).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogModel {
    pub provider_id: Id,
    pub model_id: String,
    pub name: String,
    pub source: String,
    pub fetched_at: u64,
    pub expires_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_input: Option<bool>,
}

impl CatalogModel {
    pub fn from_catalog(source: &str, fetched_at: u64, expires_at: u64, info: &ModelInfo) -> Self {
        Self {
            provider_id: info.key.provider,
            model_id: info.key.model.clone(),
            name: info.name.clone(),
            source: source.to_owned(),
            fetched_at,
            expires_at,
            context_limit: info.context_limit,
            output_limit: info.output_limit,
            reasoning: info.reasoning,
            reasoning_efforts: info.reasoning_efforts.clone(),
            image_input: info.image_input,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InitializeResult {
    pub protocol_version: u32,
    pub server_name: String,
    pub server_version: String,
    pub build_id: String,
    pub capabilities: ServerCapabilities,
    pub models: Vec<CatalogModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: Id,
    pub title: String,
    pub mode: Mode,
    pub state: RunState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelKey>,
    pub message_count: usize,
    pub pending_approvals: usize,
}

impl SessionSummary {
    pub fn from_thread(thread: &Thread) -> Self {
        Self {
            session_id: thread.id,
            title: thread.title.clone(),
            mode: thread.mode,
            state: thread.state.clone(),
            model: thread.model.clone(),
            message_count: thread.messages.len(),
            pending_approvals: thread.approvals.len(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub approval_id: Id,
    pub message_id: Id,
    pub call_id: String,
    pub tool: String,
    pub arguments: serde_json::Value,
    pub digest: String,
    pub capabilities: Vec<Capability>,
    pub requested_at: u64,
}

impl PendingApproval {
    pub fn from_request(req: &ApprovalRequest) -> Self {
        Self {
            approval_id: req.id,
            message_id: req.message,
            call_id: req.call.clone(),
            tool: req.tool.clone(),
            arguments: parse_arguments(&req.arguments),
            digest: req.digest.clone(),
            capabilities: req.capabilities.iter().copied().collect(),
            requested_at: req.requested_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionDetail {
    pub session_id: Id,
    pub title: String,
    pub mode: Mode,
    pub state: RunState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelKey>,
    pub capabilities: Vec<Capability>,
    pub approval_mode: ApprovalMode,
    pub message_count: usize,
    pub pending_approvals: Vec<PendingApproval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<StructuredError>,
}

impl SessionDetail {
    pub fn from_thread(thread: &Thread) -> Self {
        Self {
            session_id: thread.id,
            title: thread.title.clone(),
            mode: thread.mode,
            state: thread.state.clone(),
            model: thread.model.clone(),
            capabilities: thread.grant.capabilities.iter().copied().collect(),
            approval_mode: thread.approval_mode,
            message_count: thread.messages.len(),
            pending_approvals: thread
                .approvals
                .iter()
                .map(PendingApproval::from_request)
                .collect(),
            error: thread.error.as_ref().map(StructuredError::from_report),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendTurnAccepted {
    pub session_id: Id,
    pub turn_id: Id,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelTurnResult {
    pub session_id: Id,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<Id>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveApprovalResult {
    pub session_id: Id,
    pub approval_id: Id,
    pub decision: ApprovalDecision,
}

/// Structured wire error preserving stable codes, causes and correlation IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub causes: Vec<String>,
}

impl StructuredError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            correlation_id: None,
            causes: Vec::new(),
        }
    }

    pub fn from_report(report: &ErrorReport) -> Self {
        Self {
            code: error_kind_code(report.kind).to_owned(),
            message: report.message.clone(),
            correlation_id: report.correlation.map(|id| id.to_string()),
            causes: report.causes().map(|c| c.message.clone()).collect(),
        }
    }
}

fn error_kind_code(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::InvalidRequest => "invalid_request",
        ErrorKind::NotFound => "not_found",
        ErrorKind::Conflict => "conflict",
        ErrorKind::PermissionDenied => "permission_denied",
        ErrorKind::Unavailable => "unavailable",
        ErrorKind::Timeout => "timeout",
        ErrorKind::Cancelled => "cancelled",
        ErrorKind::Protocol => "protocol",
        ErrorKind::Provider => "provider",
        ErrorKind::Storage => "storage",
        ErrorKind::Internal => "internal",
        ErrorKind::Other => "gateway_error",
    }
}

/// Sequenced turn event emitted by the bridge during a running turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessEvent {
    pub session_id: Id,
    pub turn_id: Id,
    pub sequence: u64,
    #[serde(flatten)]
    pub payload: TurnEvent,
}

/// Streamed turn lifecycle events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnEvent {
    TextDelta {
        message_id: Id,
        delta: String,
    },
    ReasoningDelta {
        message_id: Id,
        delta: String,
    },
    ToolCall {
        call_id: String,
        message_id: Id,
        tool: String,
        arguments: serde_json::Value,
        digest: String,
        state: ToolCallState,
    },
    ToolResult {
        call_id: String,
        message_id: Id,
        tool: String,
        state: ToolCallState,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<StructuredError>,
    },
    ApprovalRequired {
        approval_id: Id,
        message_id: Id,
        call_id: String,
        tool: String,
        arguments: serde_json::Value,
        digest: String,
        capabilities: Vec<Capability>,
        requested_at: u64,
    },
    TurnComplete {
        state: RunState,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<StructuredError>,
    },
    Error {
        error: StructuredError,
    },
}

/// One-time startup handshake line printed to stdout in `--ws-loopback` mode.
///
/// The token is included only in this startup JSON line (read by the launching
/// process over its private stdout pipe) and is redacted in `Debug` output so
/// it never appears in tracing logs or error messages.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsStartupHandshake {
    pub ready: bool,
    pub url: String,
    pub protocol_version: u32,
    pub auth_header: String,
    pub auth_scheme: String,
    pub token: String,
}

impl fmt::Debug for WsStartupHandshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsStartupHandshake")
            .field("ready", &self.ready)
            .field("url", &self.url)
            .field("protocol_version", &self.protocol_version)
            .field("auth_header", &self.auth_header)
            .field("auth_scheme", &self.auth_scheme)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

pub(crate) fn parse_arguments(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_owned()))
}
