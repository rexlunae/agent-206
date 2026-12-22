//! ACP v1 protocol helpers: custom requests, config option mapping, catalog
//! model resolution, multimodal bounds, transcript replay and elicitation
//! schemas.
use a206_core::{
    CodingBackend, ErrorKind, ErrorReport, ImageAttachment, ImageType, MAX_IMAGE_BYTES, MAX_IMAGES,
    Message, Mode, ModelInfo, ModelKey, PromptAnswer, Role, RunState, Snapshot, TextAttachment,
    Thread, ToolCallState, UserPrompt,
};
use agent_client_protocol::schema::v1::*;
use agent_client_protocol::{JsonRpcMessage, JsonRpcRequest, JsonRpcResponse, UntypedMessage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Wire method name for explicit model switching (`session/set_model`).
pub const SESSION_SET_MODEL_METHOD_NAME: &str = "session/set_model";

/// Config option IDs advertised in `session/new`, `session/load`,
/// `session/resume`, `session/fork` and `session/set_config_option`.
pub const CONFIG_MODE: &str = "mode";
pub const CONFIG_MODEL: &str = "model";
pub const CONFIG_THOUGHT_LEVEL: &str = "thought_level";
/// Sentinel value for automatic (unset) reasoning effort.
pub const EFFORT_AUTO: &str = "auto";

/// Default page size for `session/list` when no `_meta.limit` is supplied.
pub const DEFAULT_LIST_LIMIT: usize = 50;
/// Upper bound on a single `session/list` page.
pub const MAX_LIST_LIMIT: usize = 200;
/// Most bytes of tool output carried in one ACP tool call update.
pub const MAX_OUTPUT: usize = 64 * 1024;
/// Longest attachment name accepted by the gateway.
pub const MAX_NAME: usize = 255;
/// Maximum byte length of ACP working directory metadata.
pub const MAX_CWD_BYTES: usize = 4096;

/// Typed validation and protocol failures mapped to structured JSON-RPC errors.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("gateway unavailable")]
    GatewayUnavailable,
    #[error("invalid session identifier")]
    InvalidSessionId,
    #[error("session not found")]
    SessionNotFound,
    #[error("this ACP server is bound to a single conversation")]
    PinnedSessionMismatch,
    #[error("forking is disabled when bound to a single conversation")]
    ForkDisabledWhenPinned,
    #[error("session is closed; call session/load or session/resume to reattach")]
    SessionClosed,
    #[error("working directory must be printable UTF-8 up to {MAX_CWD_BYTES} bytes")]
    InvalidCwd,
    #[error(
        "too many concurrent prompts are running on this ACP connection (limit: {limit}); wait for a prompt to finish or cancel one"
    )]
    TooManyConcurrentPrompts { limit: usize },
    #[error("MCP server installation must be approved in the application")]
    McpServersDisallowed,
    #[error("invalid pagination cursor")]
    InvalidCursor,
    #[error("invalid pagination limit; must be a positive integer")]
    InvalidLimit,
    #[error("unsupported mode: {mode}")]
    UnsupportedMode { mode: String },
    #[error("agent-only mode cannot be selected directly: {mode}")]
    AgentOnlyMode { mode: String },
    #[error("model catalog has expired; refresh the provider before selecting this model")]
    ModelCatalogExpired,
    #[error("model is not listed in any live provider catalog: {model}")]
    ModelNotListed { model: String },
    #[error("model name matches multiple providers; qualify as <provider-id>/<model>: {model}")]
    AmbiguousModel { model: String },
    #[error("no model selected; choose a model before setting reasoning effort")]
    NoModelForEffort,
    #[error("reasoning effort is not advertised by the selected model API: {effort}")]
    UnsupportedEffort { effort: String },
    #[error(
        "this conversation runs on an external ACP agent that manages its own model and reasoning effort; switch its backend to Agent 206 first"
    )]
    ExternalBackendModelManaged,
    #[error("unknown session configuration option: {id}")]
    UnknownConfigOption { id: String },
    #[error("configuration option expects a string value: {id}")]
    ExpectedStringConfigValue { id: String },
    #[error("only text resources can be attached")]
    BinaryResourceUnsupported,
    #[error("audio prompts are not supported")]
    AudioUnsupported,
    #[error("at most {MAX_IMAGES} images may be attached per prompt")]
    TooManyImages,
    #[error("images can be at most {} MiB", MAX_IMAGE_BYTES / (1024 * 1024))]
    ImageTooLarge,
    #[error("image data is not valid base64")]
    InvalidBase64Image,
    #[error("unsupported image MIME type: {mime}")]
    UnsupportedImageMime { mime: String },
    #[error("image bytes are not a supported PNG, JPEG, GIF or WebP image")]
    UnsupportedImageBytes,
    #[error("declared image MIME type {declared} does not match image bytes ({actual})")]
    ImageMimeMismatch {
        declared: String,
        actual: &'static str,
    },
    #[error("slash command error: {detail}")]
    InvalidSlashCommand { detail: String },
    #[error("gateway error: {}", report.message)]
    Gateway { report: ErrorReport },
}

impl ProtocolError {
    pub fn into_rpc(self) -> Error {
        match self {
            Self::GatewayUnavailable => Error::internal_error().data(serde_json::json!({
                "kind": "unavailable",
                "message": "Gateway unavailable",
            })),
            Self::SessionNotFound => Error::resource_not_found(None).data(serde_json::json!({
                "kind": "not_found",
                "message": "Session not found",
            })),
            Self::Gateway { report } => rpc_error_from_report(&report),
            other => {
                let code_kind = match &other {
                    Self::PinnedSessionMismatch
                    | Self::ForkDisabledWhenPinned
                    | Self::McpServersDisallowed
                    | Self::AgentOnlyMode { .. } => "denied",
                    Self::ModelCatalogExpired => "catalog_expired",
                    Self::SessionClosed | Self::ExternalBackendModelManaged => "conflict",
                    Self::TooManyConcurrentPrompts { .. } => "busy",
                    _ => "invalid",
                };
                Error::invalid_params().data(serde_json::json!({
                    "kind": code_kind,
                    "message": other.to_string(),
                }))
            }
        }
    }
}

/// Convert a structured gateway [`ErrorReport`] into a JSON-RPC [`Error`]
/// keeping its kind, message, causes and correlation ID inspectable.
pub fn rpc_error_from_report(report: &ErrorReport) -> Error {
    let base = match report.kind {
        ErrorKind::NotFound => Error::resource_not_found(None),
        ErrorKind::InvalidRequest | ErrorKind::PermissionDenied | ErrorKind::Conflict => {
            Error::invalid_params()
        }
        ErrorKind::Cancelled => Error::request_cancelled(),
        _ => Error::internal_error(),
    };
    let data = serde_json::to_value(report).unwrap_or_else(|_| {
        serde_json::json!({
            "kind": report.kind.label(),
            "message": report.message,
        })
    });
    base.data(data)
}

/// Request parameters for `session/set_model`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionModelRequest {
    pub session_id: SessionId,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl SetSessionModelRequest {
    pub fn new(session_id: impl Into<SessionId>, model_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            model_id: model_id.into(),
            meta: None,
        }
    }
}

/// Response to `session/set_model`.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionModelResponse {
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Meta>,
}

impl SetSessionModelResponse {
    pub fn new() -> Self {
        Self::default()
    }
}

impl JsonRpcMessage for SetSessionModelRequest {
    fn matches_method(method: &str) -> bool {
        method == SESSION_SET_MODEL_METHOD_NAME
    }

    fn method(&self) -> &str {
        SESSION_SET_MODEL_METHOD_NAME
    }

    fn to_untyped_message(&self) -> Result<UntypedMessage, agent_client_protocol::Error> {
        UntypedMessage::new(SESSION_SET_MODEL_METHOD_NAME, self)
    }

    fn parse_message(
        method: &str,
        params: &impl Serialize,
    ) -> Result<Self, agent_client_protocol::Error> {
        if method != SESSION_SET_MODEL_METHOD_NAME {
            return Err(agent_client_protocol::Error::method_not_found());
        }
        let value = serde_json::to_value(params)
            .map_err(agent_client_protocol::Error::into_internal_error)?;
        serde_json::from_value(value)
            .map_err(|err| agent_client_protocol::Error::invalid_params().data(err.to_string()))
    }
}

impl JsonRpcRequest for SetSessionModelRequest {
    type Response = SetSessionModelResponse;
}

impl JsonRpcResponse for SetSessionModelResponse {
    fn into_json(self, _method: &str) -> Result<serde_json::Value, agent_client_protocol::Error> {
        serde_json::to_value(self).map_err(agent_client_protocol::Error::into_internal_error)
    }

    fn from_value(
        _method: &str,
        value: serde_json::Value,
    ) -> Result<Self, agent_client_protocol::Error> {
        if value.is_null() {
            return Ok(Self::default());
        }
        serde_json::from_value(value)
            .map_err(|err| agent_client_protocol::Error::invalid_params().data(err.to_string()))
    }
}

/// Stable ACP mode ID matching `Mode`'s snake_case wire name.
pub fn mode_id(mode: Mode) -> &'static str {
    match mode {
        Mode::Chat => "chat",
        Mode::Plan => "plan",
        Mode::Code => "code",
        Mode::Review => "review",
        Mode::Research => "research",
        Mode::Operate => "operate",
        Mode::Manage => "manage",
    }
}

/// Parse an ACP mode identifier into a gateway [`Mode`], refusing agent-only modes.
pub fn parse_mode(raw: &str) -> Result<Mode, ProtocolError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "chat" => Ok(Mode::Chat),
        "plan" => Ok(Mode::Plan),
        "code" => Ok(Mode::Code),
        "review" => Ok(Mode::Review),
        "research" => Ok(Mode::Research),
        "operate" | "manage" => Err(ProtocolError::AgentOnlyMode {
            mode: raw.to_owned(),
        }),
        _ => Err(ProtocolError::UnsupportedMode {
            mode: raw.to_owned(),
        }),
    }
}

/// Mode state advertised for `thread`. Staffed and helper conversations keep
/// their fixed mode; plain conversations may switch across `Mode::ALL`.
pub fn session_mode_state(thread: &Thread) -> SessionModeState {
    let modes: Vec<Mode> = if thread.agent.is_some() || thread.works_as.is_some() {
        vec![thread.mode]
    } else {
        Mode::ALL.to_vec()
    };
    let available = modes
        .into_iter()
        .map(|mode| {
            SessionMode::new(mode_id(mode), mode.label()).description(mode.default_prompt())
        })
        .collect();
    SessionModeState::new(mode_id(thread.mode), available)
}

/// Canonical ACP model identifier (`<provider-uuid>/<model-id>`).
pub fn canonical_model_id(key: &ModelKey) -> String {
    format!("{}/{}", key.provider, key.model)
}

/// Live (non-expired) models across all provider catalogs in `snapshot`.
pub fn live_catalog_models(snapshot: &Snapshot, now: u64) -> Vec<&ModelInfo> {
    snapshot
        .catalogs
        .iter()
        .filter(|catalog| !catalog.stale(now))
        .flat_map(|catalog| catalog.models.iter())
        .collect()
}

/// Resolve an ACP `model_id` strictly against live API catalogs.
///
/// Accepts canonical `<provider-uuid>/<model-id>` or an unambiguous `<model-id>`.
/// Refuses expired or unlisted models without any hardcoded fallback.
pub fn resolve_catalog_model(
    snapshot: &Snapshot,
    raw: &str,
    now: u64,
) -> Result<ModelKey, ProtocolError> {
    let requested = raw.trim();
    if requested.is_empty() {
        return Err(ProtocolError::ModelNotListed {
            model: raw.to_owned(),
        });
    }
    let live = live_catalog_models(snapshot, now);
    if let Some(exact) = live
        .iter()
        .find(|info| canonical_model_id(&info.key) == requested)
    {
        return Ok(exact.key.clone());
    }
    let bare_matches: Vec<&ModelInfo> = live
        .iter()
        .copied()
        .filter(|info| info.key.model == requested)
        .collect();
    match bare_matches.as_slice() {
        [only] => return Ok(only.key.clone()),
        many if many.len() > 1 => {
            return Err(ProtocolError::AmbiguousModel {
                model: requested.to_owned(),
            });
        }
        _ => {}
    }
    // Check whether the model exists only in expired catalogs so the client
    // gets an actionable catalog-expired error.
    let in_expired = snapshot.catalogs.iter().any(|catalog| {
        catalog.stale(now)
            && catalog.models.iter().any(|info| {
                canonical_model_id(&info.key) == requested || info.key.model == requested
            })
    });
    if in_expired {
        Err(ProtocolError::ModelCatalogExpired)
    } else {
        Err(ProtocolError::ModelNotListed {
            model: requested.to_owned(),
        })
    }
}

/// Reasoning efforts advertised by the live API catalog for `model`.
pub fn advertised_efforts<'a>(
    snapshot: &'a Snapshot,
    model: Option<&ModelKey>,
    now: u64,
) -> &'a [String] {
    let Some(key) = model else {
        return &[];
    };
    snapshot
        .catalogs
        .iter()
        .filter(|catalog| !catalog.stale(now))
        .flat_map(|catalog| catalog.models.iter())
        .find(|info| &info.key == key)
        .map_or(&[], |info| info.reasoning_efforts.as_slice())
}

/// Typed session configuration options derived strictly from live gateway state.
pub fn config_options(snapshot: &Snapshot, thread: &Thread, now: u64) -> Vec<SessionConfigOption> {
    let mut options = Vec::new();

    // 1. Mode option.
    let mode_state = session_mode_state(thread);
    let mode_choices: Vec<SessionConfigSelectOption> = mode_state
        .available_modes
        .into_iter()
        .map(|mode| {
            let mut opt = SessionConfigSelectOption::new(mode.id.0, mode.name);
            if let Some(desc) = mode.description {
                opt = opt.description(desc);
            }
            opt
        })
        .collect();
    options.push(
        SessionConfigOption::select(CONFIG_MODE, "Mode", mode_id(thread.mode), mode_choices)
            .description("Conversation mode and capability ceiling")
            .category(SessionConfigOptionCategory::Mode),
    );

    // External ACP agents run under their own sign-in and manage their own
    // model and reasoning effort; hide gateway catalog selectors until the
    // conversation switches back to a gateway-managed backend.
    if thread.backend != CodingBackend::Acp {
        // 2. Live API-catalog model option (only advertised when live models exist).
        let live_models = live_catalog_models(snapshot, now);
        if !live_models.is_empty() {
            let model_choices: Vec<SessionConfigSelectOption> = live_models
                .iter()
                .map(|info| {
                    let provider_label = snapshot
                        .provider(info.key.provider)
                        .map_or_else(|| info.key.provider.to_string(), |p| p.label.clone());
                    let value = canonical_model_id(&info.key);
                    let label = if info.name.is_empty() {
                        info.key.model.clone()
                    } else {
                        info.name.clone()
                    };
                    SessionConfigSelectOption::new(value, label)
                        .description(format!("Provider: {provider_label}"))
                })
                .collect();
            let current_model = thread
                .model
                .as_ref()
                .map(canonical_model_id)
                .unwrap_or_default();
            options.push(
                SessionConfigOption::select(CONFIG_MODEL, "Model", current_model, model_choices)
                    .description("Model selected from the gateway's live provider catalogs")
                    .category(SessionConfigOptionCategory::Model),
            );
        }

        // 3. API-advertised reasoning effort option (never fabricated).
        let efforts = advertised_efforts(snapshot, thread.model.as_ref(), now);
        if !efforts.is_empty() {
            let mut effort_choices = Vec::with_capacity(efforts.len() + 1);
            effort_choices.push(
                SessionConfigSelectOption::new(EFFORT_AUTO, "Auto")
                    .description("Use the provider's default reasoning effort"),
            );
            for level in efforts {
                effort_choices.push(SessionConfigSelectOption::new(level.clone(), level.clone()));
            }
            let current_effort = thread
                .effort
                .as_deref()
                .filter(|e| efforts.iter().any(|allowed| allowed == e))
                .unwrap_or(EFFORT_AUTO)
                .to_owned();
            options.push(
                SessionConfigOption::select(
                    CONFIG_THOUGHT_LEVEL,
                    "Reasoning effort",
                    current_effort,
                    effort_choices,
                )
                .description("Reasoning effort advertised by the selected model API")
                .category(SessionConfigOptionCategory::ThoughtLevel),
            );
        }
    }

    options
}

/// Convert Unix seconds to an ISO-8601 UTC timestamp string.
pub fn format_timestamp(unix_seconds: u64) -> Option<String> {
    if unix_seconds == 0 {
        return None;
    }
    i64::try_from(unix_seconds)
        .ok()
        .and_then(|secs| jiff::Timestamp::from_second(secs).ok())
        .map(|ts| ts.to_string())
}

/// Validate and normalize editor working directory metadata for ACP sessions.
///
/// This metadata is stored solely for `session/list` display and `cwd`
/// filtering; it never confers workspace grants or attaches a project.
pub fn parse_acp_cwd(path: &std::path::Path) -> Result<Option<String>, ProtocolError> {
    let Some(raw) = path.to_str() else {
        return Err(ProtocolError::InvalidCwd);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.trim().is_empty() || raw.len() > MAX_CWD_BYTES || raw.chars().any(char::is_control) {
        return Err(ProtocolError::InvalidCwd);
    }
    Ok(Some(raw.to_owned()))
}

/// Working directory (`cwd`) of `thread`: its recorded ACP session `cwd`, its
/// attached project root, or `"/"`.
pub fn thread_cwd(snapshot: &Snapshot, thread: &Thread) -> PathBuf {
    if let Some(cwd) = thread.acp_cwd.as_deref().filter(|s| !s.is_empty()) {
        return PathBuf::from(cwd);
    }
    thread
        .project
        .and_then(|project_id| snapshot.projects.iter().find(|p| p.id == project_id))
        .map(|project| PathBuf::from(&project.root))
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Latest activity timestamp (Unix seconds) on `thread`.
pub fn thread_updated_at(thread: &Thread) -> u64 {
    thread.messages.last().map_or(0, |message| message.at)
}

fn run_state_name(state: &RunState) -> &'static str {
    match state {
        RunState::Idle => "idle",
        RunState::Running => "running",
        RunState::Cancelling => "cancelling",
        RunState::Complete => "complete",
        RunState::Failed => "failed",
        RunState::Cancelled => "cancelled",
    }
}

/// Build an ACP [`SessionInfo`] summarizing a gateway conversation.
pub fn session_info(snapshot: &Snapshot, thread: &Thread) -> SessionInfo {
    let mut meta = Meta::new();
    meta.insert("mode".into(), serde_json::json!(mode_id(thread.mode)));
    meta.insert(
        "state".into(),
        serde_json::json!(run_state_name(&thread.state)),
    );
    if let Some(agent) = &thread.agent {
        meta.insert("agent".into(), serde_json::json!(agent.id));
    }
    if let Some(project_id) = thread.project {
        meta.insert(
            "projectId".into(),
            serde_json::json!(project_id.to_string()),
        );
        if let Some(project) = snapshot.projects.iter().find(|p| p.id == project_id) {
            meta.insert("projectName".into(), serde_json::json!(project.name));
        }
    }
    if thread.backend == CodingBackend::Acp {
        meta.insert("backend".into(), serde_json::json!("acp"));
        if let Some(agent) = &thread.acp_agent {
            meta.insert("acpAgent".into(), serde_json::json!(agent));
        }
    } else {
        if let Some(model) = &thread.model {
            meta.insert("model".into(), serde_json::json!(canonical_model_id(model)));
        }
        if let Some(effort) = &thread.effort {
            meta.insert("effort".into(), serde_json::json!(effort));
        }
    }

    SessionInfo::new(thread.id.to_string(), thread_cwd(snapshot, thread))
        .title(thread.title.clone())
        .updated_at(format_timestamp(thread_updated_at(thread)))
        .meta(meta)
}

/// List visible conversations with optional `cwd` filter and cursor/limit pagination.
pub fn list_sessions_page(
    snapshot: &Snapshot,
    pinned: Option<a206_core::Id>,
    request: &ListSessionsRequest,
) -> Result<ListSessionsResponse, ProtocolError> {
    let limit = match request.meta.as_ref().and_then(|meta| meta.get("limit")) {
        None => DEFAULT_LIST_LIMIT,
        Some(value) => {
            let requested = value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or(ProtocolError::InvalidLimit)?;
            requested.min(MAX_LIST_LIMIT)
        }
    };

    let mut threads: Vec<&Thread> = snapshot
        .threads
        .iter()
        .filter(|thread| pinned.is_none_or(|id| thread.id == id))
        .filter(|thread| {
            request
                .cwd
                .as_ref()
                .is_none_or(|cwd| thread_cwd(snapshot, thread) == *cwd)
        })
        .collect();

    // Deterministic ordering: most recently updated first, then UUID string ascending.
    threads.sort_by(|a, b| {
        thread_updated_at(b)
            .cmp(&thread_updated_at(a))
            .then_with(|| a.id.to_string().cmp(&b.id.to_string()))
    });

    let offset = match request.cursor.as_deref() {
        None | Some("") => 0usize,
        Some(cursor) => {
            let parsed = cursor
                .parse::<usize>()
                .map_err(|_| ProtocolError::InvalidCursor)?;
            if parsed > threads.len() {
                return Err(ProtocolError::InvalidCursor);
            }
            parsed
        }
    };

    let end = offset.saturating_add(limit).min(threads.len());
    let sessions = threads[offset..end]
        .iter()
        .map(|thread| session_info(snapshot, thread))
        .collect();
    let next_cursor = (end < threads.len()).then(|| end.to_string());

    Ok(ListSessionsResponse::new(sessions).next_cursor(next_cursor))
}

/// ACP slash commands advertised via `available_commands_update` for a thread
/// on `backend`. `/compact`, `/pause`, and `/resume` are native-only; an
/// external ACP agent also owns its model and reasoning effort, so `/model`
/// and `/effort` are not offered for it (a client that sends them anyway is
/// still refused).
pub fn available_commands(backend: CodingBackend) -> Vec<AvailableCommand> {
    let managed_externally = backend == CodingBackend::Acp;
    let commands = vec![
        AvailableCommand::new(
            "compact",
            "Summarize earlier messages, keeping the latest turn",
        ),
        AvailableCommand::new("rename", "Rename this conversation").input(
            AvailableCommandInput::Unstructured(UnstructuredCommandInput::new("New title")),
        ),
        AvailableCommand::new("mode", "Switch this conversation's mode").input(
            AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
                "chat | plan | code | review | research",
            )),
        ),
        AvailableCommand::new("model", "Select a model from the gateway's live catalog").input(
            AvailableCommandInput::Unstructured(UnstructuredCommandInput::new("provider/model")),
        ),
        AvailableCommand::new("effort", "Set API-advertised reasoning effort (or auto)").input(
            AvailableCommandInput::Unstructured(UnstructuredCommandInput::new("level | auto")),
        ),
        AvailableCommand::new("pause", "Pause the running response before its next round"),
        AvailableCommand::new("resume", "Resume a paused response"),
        AvailableCommand::new("stop", "Stop the running response"),
    ];
    commands
        .into_iter()
        .filter(|command| match command.name.as_str() {
            "compact" | "pause" | "resume" => backend == CodingBackend::Native,
            "model" | "effort" => !managed_externally,
            _ => true,
        })
        .collect()
}

/// Parsed slash command from a single-text prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashAction {
    Compact,
    Rename(String),
    Mode(String),
    Model(String),
    Effort(Option<String>),
    Pause,
    Resume,
    Stop,
}

/// Interpret a plain-text prompt as an optional slash command.
///
/// A leading `//` escapes a literal `/` message; unknown `/...` text (such as
/// a filesystem path) is left untouched as an ordinary prompt message.
pub fn parse_slash_command(blocks: &[ContentBlock]) -> Result<Option<SlashAction>, ProtocolError> {
    let [ContentBlock::Text(content)] = blocks else {
        return Ok(None);
    };
    let trimmed = content.text.trim();
    if trimmed.starts_with("//") {
        return Ok(None);
    }
    let Some(rest) = trimmed.strip_prefix('/') else {
        return Ok(None);
    };
    let (name, arg) = match rest.split_once(char::is_whitespace) {
        Some((name, arg)) => (name, arg.trim()),
        None => (rest, ""),
    };
    let action = match name {
        "compact" => {
            if !arg.is_empty() {
                return Err(ProtocolError::InvalidSlashCommand {
                    detail: "/compact takes no arguments".into(),
                });
            }
            SlashAction::Compact
        }
        "rename" => {
            if arg.is_empty() {
                return Err(ProtocolError::InvalidSlashCommand {
                    detail: "provide a title after /rename".into(),
                });
            }
            SlashAction::Rename(arg.to_owned())
        }
        "mode" => {
            if arg.is_empty() {
                return Err(ProtocolError::InvalidSlashCommand {
                    detail: "provide a mode name after /mode".into(),
                });
            }
            SlashAction::Mode(arg.to_owned())
        }
        "model" => {
            if arg.is_empty() {
                return Err(ProtocolError::InvalidSlashCommand {
                    detail: "provide a model ID after /model".into(),
                });
            }
            SlashAction::Model(arg.to_owned())
        }
        "effort" => {
            let level = if arg.is_empty() || arg.eq_ignore_ascii_case(EFFORT_AUTO) {
                None
            } else {
                Some(arg.to_owned())
            };
            SlashAction::Effort(level)
        }
        "pause" => {
            if !arg.is_empty() {
                return Err(ProtocolError::InvalidSlashCommand {
                    detail: "/pause takes no arguments".into(),
                });
            }
            SlashAction::Pause
        }
        "resume" => {
            if !arg.is_empty() {
                return Err(ProtocolError::InvalidSlashCommand {
                    detail: "/resume takes no arguments".into(),
                });
            }
            SlashAction::Resume
        }
        "stop" => {
            if !arg.is_empty() {
                return Err(ProtocolError::InvalidSlashCommand {
                    detail: "/stop takes no arguments".into(),
                });
            }
            SlashAction::Stop
        }
        _ => return Ok(None),
    };
    Ok(Some(action))
}

/// Replay notifications for `messages` during `session/load`, including stored
/// user text attachments and images (resolved via `Command::ReadImage`, with a
/// `ResourceLink` reference fallback when image bytes cannot be read).
pub async fn replay_updates<G: super::Gateway>(
    gateway: &G,
    messages: &[Message],
) -> Vec<SessionUpdate> {
    use base64::Engine as _;
    let mut updates = Vec::new();
    for message in messages {
        match message.role {
            Role::User => {
                if !message.text.is_empty() {
                    updates.push(SessionUpdate::UserMessageChunk(ContentChunk::new(
                        message.text.clone().into(),
                    )));
                }
                for attachment in &message.attachments {
                    let uri = attachment
                        .path
                        .as_ref()
                        .map(|attached| attached.path.clone())
                        .unwrap_or_else(|| attachment.name.clone());
                    let resource =
                        EmbeddedResource::new(EmbeddedResourceResource::TextResourceContents(
                            TextResourceContents::new(attachment.text.clone(), uri)
                                .mime_type("text/plain"),
                        ));
                    updates.push(SessionUpdate::UserMessageChunk(ContentChunk::new(
                        ContentBlock::Resource(resource),
                    )));
                }
                for image in &message.images {
                    let block = match gateway
                        .call(a206_core::Command::ReadImage {
                            digest: image.digest.clone(),
                        })
                        .await
                    {
                        Some(a206_core::Reply::ImageData(bytes))
                            if bytes.len() <= MAX_IMAGE_BYTES =>
                        {
                            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            let mut content = ImageContent::new(encoded, image.media_type.mime());
                            if !image.name.is_empty() {
                                content = content.uri(image.name.clone());
                            }
                            ContentBlock::Image(content)
                        }
                        _ => {
                            let label = if image.name.is_empty() {
                                image.digest.clone()
                            } else {
                                image.name.clone()
                            };
                            let mut link =
                                ResourceLink::new(label, format!("image://{}", image.digest))
                                    .mime_type(image.media_type.mime());
                            if let Ok(size) = i64::try_from(image.size) {
                                link = link.size(size);
                            }
                            ContentBlock::ResourceLink(link)
                        }
                    };
                    updates.push(SessionUpdate::UserMessageChunk(ContentChunk::new(block)));
                }
            }
            Role::Assistant => {
                if !message.reasoning.is_empty() {
                    updates.push(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                        message.reasoning.clone().into(),
                    )));
                }
                if !message.text.is_empty() {
                    updates.push(SessionUpdate::AgentMessageChunk(ContentChunk::new(
                        message.text.clone().into(),
                    )));
                }
                for call in &message.tool_calls {
                    updates.push(SessionUpdate::ToolCall(
                        ToolCall::new(call_id(message.id, &call.id), call.tool.clone())
                            .kind(kind(&call.tool))
                            .status(status(&call.state))
                            .raw_input(arguments(&call.arguments))
                            .content(output(call)),
                    ));
                }
            }
            Role::System if message.compaction.is_some() => {
                if !message.text.is_empty() {
                    updates.push(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                        format!("[Compaction summary]\n{}", message.text).into(),
                    )));
                }
            }
            Role::System | Role::Tool => {}
        }
    }
    updates
}

/// Build an ACP v1 form-mode elicitation request for an `ask_user` [`UserPrompt`].
pub fn elicitation_for_prompt(session: SessionId, prompt: &UserPrompt) -> CreateElicitationRequest {
    let mut schema = ElicitationSchema::new().title("Agent question");
    if prompt.choices.is_empty() {
        let field = StringPropertySchema::new()
            .title("Answer")
            .min_length(1)
            .max_length(a206_core::prompts::MAX_ANSWER as u32);
        schema = schema.property("answer", field, true);
    } else if !prompt.other {
        let options: Vec<EnumOption> = prompt
            .choices
            .iter()
            .enumerate()
            .map(|(index, label)| EnumOption::new(index.to_string(), label.clone()))
            .collect();
        let field = StringPropertySchema::new().title("Choice").one_of(options);
        schema = schema.property("choice", field, true);
    } else {
        let options: Vec<EnumOption> = prompt
            .choices
            .iter()
            .enumerate()
            .map(|(index, label)| EnumOption::new(index.to_string(), label.clone()))
            .collect();
        let choice_field = StringPropertySchema::new()
            .title("Suggested answer")
            .one_of(options);
        let text_field = StringPropertySchema::new()
            .title("Or answer in your own words")
            .max_length(a206_core::prompts::MAX_ANSWER as u32);
        schema = schema
            .property("choice", choice_field, false)
            .property("answer", text_field, false);
    }

    let mut meta = Meta::new();
    meta.insert("promptId".into(), serde_json::json!(prompt.id.to_string()));
    meta.insert("callId".into(), serde_json::json!(prompt.call));

    CreateElicitationRequest::new(
        ElicitationFormMode::new(ElicitationSessionScope::new(session), schema),
        prompt.question.clone(),
    )
    .meta(meta)
}

/// Interpret a client's [`CreateElicitationResponse`] into a validated [`PromptAnswer`].
pub fn parse_elicitation_answer(
    prompt: &UserPrompt,
    response: CreateElicitationResponse,
) -> PromptAnswer {
    let ElicitationAction::Accept(accept) = response.action else {
        return PromptAnswer::Decline;
    };
    let Some(content) = accept.content else {
        return PromptAnswer::Decline;
    };
    let candidate = extract_prompt_answer(prompt, &content);
    match prompt.check(&candidate) {
        Ok(()) => candidate,
        Err(_) => PromptAnswer::Decline,
    }
}

fn extract_prompt_answer(
    prompt: &UserPrompt,
    content: &BTreeMap<String, ElicitationContentValue>,
) -> PromptAnswer {
    if let Some(choice_val) = content.get("choice")
        && let Some(index) = parse_choice_value(prompt, choice_val)
    {
        return PromptAnswer::Choice { index };
    }
    if let Some(ElicitationContentValue::String(text)) = content.get("answer") {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            if !prompt.other
                && let Some(index) = parse_choice_str(prompt, trimmed)
            {
                return PromptAnswer::Choice { index };
            }
            return PromptAnswer::Text { text: text.clone() };
        }
    }
    PromptAnswer::Decline
}

fn parse_choice_value(prompt: &UserPrompt, value: &ElicitationContentValue) -> Option<u32> {
    match value {
        ElicitationContentValue::String(raw) => parse_choice_str(prompt, raw),
        ElicitationContentValue::Integer(idx) => u32::try_from(*idx)
            .ok()
            .filter(|i| (*i as usize) < prompt.choices.len()),
        _ => None,
    }
}

fn parse_choice_str(prompt: &UserPrompt, raw: &str) -> Option<u32> {
    if let Ok(index) = raw.trim().parse::<u32>()
        && (index as usize) < prompt.choices.len()
    {
        return Some(index);
    }
    prompt
        .choices
        .iter()
        .position(|choice| choice == raw)
        .and_then(|pos| u32::try_from(pos).ok())
}

/// Build a fallback `session/request_permission` request for choice-based
/// `ask_user` prompts when the client does not advertise form elicitation.
pub fn permission_for_prompt(session: SessionId, prompt: &UserPrompt) -> RequestPermissionRequest {
    let call = ToolCallUpdate::new(
        format!("prompt/{}", prompt.id),
        ToolCallUpdateFields::new()
            .title(prompt.question.clone())
            .kind(ToolKind::Other)
            .status(ToolCallStatus::Pending),
    );
    let mut options: Vec<PermissionOption> = prompt
        .choices
        .iter()
        .enumerate()
        .map(|(index, label)| {
            PermissionOption::new(
                format!("choice:{index}"),
                label.clone(),
                PermissionOptionKind::AllowOnce,
            )
        })
        .collect();
    options.push(PermissionOption::new(
        "decline",
        "Decline",
        PermissionOptionKind::RejectOnce,
    ));
    RequestPermissionRequest::new(session, call, options)
}

/// Interpret a fallback `session/request_permission` response for a choice prompt.
pub fn parse_permission_prompt_answer(
    prompt: &UserPrompt,
    response: RequestPermissionResponse,
) -> PromptAnswer {
    let RequestPermissionOutcome::Selected(selected) = response.outcome else {
        return PromptAnswer::Decline;
    };
    let Some(rest) = selected.option_id.0.as_ref().strip_prefix("choice:") else {
        return PromptAnswer::Decline;
    };
    let Ok(index) = rest.parse::<u32>() else {
        return PromptAnswer::Decline;
    };
    let candidate = PromptAnswer::Choice { index };
    match prompt.check(&candidate) {
        Ok(()) => candidate,
        Err(_) => PromptAnswer::Decline,
    }
}

/// Check that a declared MIME type is one of the four RUN-070 image formats.
fn parse_declared_image_mime(mime: &str) -> Result<Option<ImageType>, ProtocolError> {
    let normalized = mime.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Ok(None);
    }
    match normalized.as_str() {
        "image/png" => Ok(Some(ImageType::Png)),
        "image/jpeg" => Ok(Some(ImageType::Jpeg)),
        "image/gif" => Ok(Some(ImageType::Gif)),
        "image/webp" => Ok(Some(ImageType::Webp)),
        _ => Err(ProtocolError::UnsupportedImageMime {
            mime: mime.to_owned(),
        }),
    }
}

/// Decode and validate an ACP image content block against `RUN-070` limits
/// (2 MiB max, PNG/JPEG/GIF/WebP magic-byte sniff and MIME consistency).
pub fn decode_validated_image(image: &ImageContent) -> Result<(String, Vec<u8>), ProtocolError> {
    use base64::Engine as _;
    let declared = parse_declared_image_mime(&image.mime_type)?;
    // Refuse obviously oversized base64 before decoding.
    if image.data.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 + 4 {
        return Err(ProtocolError::ImageTooLarge);
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(image.data.as_bytes())
        .map_err(|_| ProtocolError::InvalidBase64Image)?;
    if data.len() > MAX_IMAGE_BYTES {
        return Err(ProtocolError::ImageTooLarge);
    }
    let sniffed = ImageType::sniff(&data).ok_or(ProtocolError::UnsupportedImageBytes)?;
    if let Some(declared_type) = declared
        && declared_type != sniffed
    {
        return Err(ProtocolError::ImageMimeMismatch {
            declared: image.mime_type.clone(),
            actual: sniffed.mime(),
        });
    }
    let image_name = image
        .uri
        .as_deref()
        .map_or_else(|| "image".to_owned(), |uri| name(uri, "image", 1));
    Ok((image_name, data))
}

/// Prepare an editor prompt's content blocks into gateway message parts,
/// staging validated images via `Command::StageImage`.
pub async fn prepare_message<G: super::Gateway>(
    gateway: &G,
    blocks: Vec<ContentBlock>,
) -> Result<(String, Vec<TextAttachment>, Vec<ImageAttachment>), ProtocolError> {
    let mut text = Vec::new();
    let mut resources = Vec::new();
    let mut images = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(content) => {
                // Match the app composer: a doubled leading slash escapes a literal slash.
                let piece = if let Some(rest) = content.text.strip_prefix("//") {
                    format!("/{rest}")
                } else {
                    content.text
                };
                text.push(piece);
            }
            ContentBlock::ResourceLink(link) => text.push(format!("[{}]({})", link.name, link.uri)),
            ContentBlock::Resource(resource) => match resource.resource {
                EmbeddedResourceResource::TextResourceContents(contents) => {
                    resources.push((contents.uri, contents.text))
                }
                _ => return Err(ProtocolError::BinaryResourceUnsupported),
            },
            ContentBlock::Image(image) => {
                if images.len() == MAX_IMAGES {
                    return Err(ProtocolError::TooManyImages);
                }
                let (image_name, data) = decode_validated_image(&image)?;
                match gateway
                    .call(a206_core::Command::StageImage {
                        name: image_name,
                        data,
                    })
                    .await
                {
                    Some(a206_core::Reply::Image(staged)) => images.push(staged),
                    Some(a206_core::Reply::Error(report)) => {
                        return Err(ProtocolError::Gateway { report });
                    }
                    _ => return Err(ProtocolError::GatewayUnavailable),
                }
            }
            _ => return Err(ProtocolError::AudioUnsupported),
        }
    }
    let resolved_names = names(resources.iter().map(|(uri, _)| uri.as_str()));
    let attachments = resources
        .into_iter()
        .zip(resolved_names)
        .map(|((_, content), file_name)| TextAttachment::new(file_name, content))
        .collect();
    Ok((text.join("\n"), attachments, images))
}

/// Map a gateway [`ToolCallState`] to an ACP [`ToolCallStatus`].
pub fn status(state: &ToolCallState) -> ToolCallStatus {
    match state {
        ToolCallState::Requested | ToolCallState::AwaitingApproval => ToolCallStatus::Pending,
        ToolCallState::Running => ToolCallStatus::InProgress,
        ToolCallState::Succeeded => ToolCallStatus::Completed,
        _ => ToolCallStatus::Failed,
    }
}

/// The finished call's bounded result or failure text.
pub fn output(call: &a206_core::ToolCall) -> Vec<ToolCallContent> {
    let text = call
        .output
        .clone()
        .or_else(|| call.error.as_ref().map(|error| error.message.clone()));
    let Some(mut text) = text else {
        return Vec::new();
    };
    if text.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[output shortened]");
    }
    vec![ToolCallContent::from(text)]
}

/// Per-message tool call ID: providers may reuse call IDs across rounds.
pub fn call_id(message: a206_core::Id, call: &str) -> String {
    format!("{message}/{call}")
}

/// A bounded attachment name from a resource's URI.
pub fn name(uri: &str, fallback: &str, depth: usize) -> String {
    let path = uri.split(['?', '#']).next().unwrap_or_default();
    let path = path.split_once("://").map_or(path, |(_, rest)| rest);
    let segments: Vec<&str> = path
        .trim_end_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let name = segments[segments.len().saturating_sub(depth)..].join("/");
    let name = name.trim();
    if name.is_empty() || name.ends_with(':') {
        return fallback.to_owned();
    }
    let mut start = name.len().saturating_sub(MAX_NAME);
    while !name.is_char_boundary(start) {
        start += 1;
    }
    name[start..].to_owned()
}

/// Disambiguate attachment names across URIs sharing the same filename.
pub fn names<'a>(uris: impl Iterator<Item = &'a str>) -> Vec<String> {
    let uris: Vec<&str> = uris.collect();
    let mut depths = vec![1; uris.len()];
    loop {
        let names: Vec<String> = uris
            .iter()
            .zip(&depths)
            .map(|(uri, depth)| name(uri, "attachment", *depth))
            .collect();
        let mut deeper = false;
        for (index, own) in names.iter().enumerate() {
            let shared = names.iter().filter(|other| *other == own).count() > 1;
            if shared && name(uris[index], "attachment", depths[index] + 1) != *own {
                depths[index] += 1;
                deeper = true;
            }
        }
        if !deeper {
            return names;
        }
    }
}

pub fn arguments(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.to_owned()))
}

/// The ACP kind an editor shows for a tool, from its name.
pub fn kind(tool: &str) -> ToolKind {
    let has = |words: &[&str]| words.iter().any(|word| tool.contains(word));
    if has(&["delete", "remove"]) {
        ToolKind::Delete
    } else if has(&["move", "rename"]) {
        ToolKind::Move
    } else if has(&["write", "edit", "patch", "commit", "stage"]) {
        ToolKind::Edit
    } else if has(&["exec", "command", "process"]) {
        ToolKind::Execute
    } else if has(&["web", "fetch", "http"]) {
        ToolKind::Fetch
    } else if has(&["search", "find"]) {
        ToolKind::Search
    } else if has(&["read", "list", "status", "diff", "log"]) {
        ToolKind::Read
    } else if has(&["plan", "think"]) {
        ToolKind::Think
    } else {
        ToolKind::Other
    }
}
