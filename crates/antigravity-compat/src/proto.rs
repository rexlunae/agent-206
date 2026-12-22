//! JSON DTOs for the Antigravity Connect HTTP+JSON compatibility surfaces.
//!
//! Response payloads serialize cleanly in `snake_case`, while incoming request
//! payloads accept both `snake_case` and ProtoJSON `camelCase` field aliases so
//! standard Connect clients and scripts interoperate seamlessly.

use crate::error::{ConnectCode, ErrorCauseDetail};
use a206_core::RunState;
use serde::{Deserialize, Deserializer, Serialize, de};
use std::{collections::HashSet, fmt};

// ---------------------------------------------------------------------------
// Health (`GET /healthz`)
// ---------------------------------------------------------------------------

/// Non-secret gateway health summary returned by `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub gateway_ready: bool,
}

// ---------------------------------------------------------------------------
// product.v1.ConversationService
// ---------------------------------------------------------------------------

/// Lifecycle state of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationState {
    #[default]
    Active,
    Archived,
}

/// Execution run state of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConversationRunState {
    #[default]
    RunStateIdle,
    RunStateRunning,
    RunStateCancelling,
    RunStateComplete,
    RunStateFailed,
    RunStateCancelled,
}

impl From<RunState> for ConversationRunState {
    fn from(value: RunState) -> Self {
        match value {
            RunState::Idle => Self::RunStateIdle,
            RunState::Running => Self::RunStateRunning,
            RunState::Cancelling => Self::RunStateCancelling,
            RunState::Complete => Self::RunStateComplete,
            RunState::Failed => Self::RunStateFailed,
            RunState::Cancelled => Self::RunStateCancelled,
        }
    }
}

/// Prompt item format used by Antigravity clients (`[{"text": "..."}]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptItem {
    pub text: String,
}

/// Accepts either a plain string prompt or a list of `{ "text": "..." }` items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PromptInput {
    Text(String),
    Items(Vec<PromptItem>),
}

impl PromptInput {
    /// Normalizes the prompt input into an optional non-empty text string.
    pub fn into_text(self) -> Option<String> {
        let combined = match self {
            Self::Text(text) => text,
            Self::Items(items) => items
                .into_iter()
                .map(|item| item.text)
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
        };
        if combined.trim().is_empty() {
            None
        } else {
            Some(combined)
        }
    }
}

/// Request for `POST /product.v1.ConversationService/CreateConversation`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateConversationRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<PromptInput>,
    #[serde(default, alias = "workspaceUris")]
    pub workspace_uris: Vec<String>,
    #[serde(
        default,
        alias = "modelAlias",
        alias = "model",
        skip_serializing_if = "Option::is_none"
    )]
    pub model_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(
        default,
        alias = "groupId",
        alias = "conversationGroupId",
        alias = "conversation_group_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub group_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Redacted, structured error from a conversation's most recent failed run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationError {
    pub code: ConnectCode,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub causes: Vec<ErrorCauseDetail>,
}

/// Response for `POST /product.v1.ConversationService/CreateConversation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateConversationResponse {
    pub conversation_id: String,
    pub state: ConversationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<ConversationError>,
}

/// Full conversation metadata returned by `GetConversation`,
/// `UpdateConversation`, and `ListConversations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationMetadata {
    pub id: String,
    pub title: String,
    pub state: ConversationState,
    pub archived: bool,
    pub starred: bool,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub workspace_uris: Vec<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub run_state: ConversationRunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<ConversationError>,
}

/// Request for `POST /product.v1.ConversationService/ListConversations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListConversationsRequest {
    #[serde(default, alias = "pageSize", skip_serializing_if = "Option::is_none")]
    pub page_size: Option<i32>,
    #[serde(default, alias = "pageToken", skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
    #[serde(default, alias = "includeArchived")]
    pub include_archived: bool,
    #[serde(default, alias = "starredOnly")]
    pub starred_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(
        default,
        alias = "groupId",
        alias = "conversationGroupId",
        alias = "conversation_group_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub group_id: Option<String>,
}

/// Response for `POST /product.v1.ConversationService/ListConversations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListConversationsResponse {
    pub conversations: Vec<ConversationMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
    pub total_size: usize,
}

/// Request for `POST /product.v1.ConversationService/GetConversation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetConversationRequest {
    #[serde(alias = "conversationId")]
    pub conversation_id: String,
}

/// Field mask representation accepting JSON arrays (`["title", "archived"]`),
/// ProtoJSON comma-separated strings (`"title,archived"`), or
/// `{ "paths": ["title", "archived"] }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UpdateMask {
    Paths(Vec<String>),
    Csv(String),
    Object { paths: Vec<String> },
}

impl UpdateMask {
    /// Extracts normalized, deduplicated, non-empty field paths from the mask,
    /// preserving first-seen order.
    pub fn into_paths(self) -> Vec<String> {
        let mut out = Vec::new();
        match self {
            Self::Paths(paths) | Self::Object { paths } => {
                let mut seen = HashSet::new();
                for p in paths {
                    let trimmed = p.trim();
                    if !trimmed.is_empty() && !seen.contains(trimmed) {
                        let owned = trimmed.to_owned();
                        seen.insert(owned.clone());
                        out.push(owned);
                    }
                }
            }
            Self::Csv(csv) => {
                let mut seen = HashSet::new();
                for p in csv.split(',') {
                    let trimmed = p.trim();
                    if !trimmed.is_empty() && seen.insert(trimmed) {
                        out.push(trimmed.to_owned());
                    }
                }
            }
        }
        out
    }
}

/// Request for `POST /product.v1.ConversationService/UpdateConversation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateConversationRequest {
    #[serde(alias = "conversationId")]
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starred: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(
        default,
        alias = "groupId",
        alias = "conversationGroupId",
        alias = "conversation_group_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub group_id: Option<String>,
    #[serde(default, alias = "updateMask", skip_serializing_if = "Option::is_none")]
    pub update_mask: Option<UpdateMask>,
}

/// Request for `POST /product.v1.ConversationService/DeleteConversation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteConversationRequest {
    #[serde(alias = "conversationId")]
    pub conversation_id: String,
}

/// Empty JSON response `{}` for `DeleteConversation`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteConversationResponse {}

// ---------------------------------------------------------------------------
// exa.language_server_pb.LanguageServerService (read-only inspection)
// ---------------------------------------------------------------------------

/// Category of an Agent 206 plugin/customization exposed via `GetAllPlugins`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Extension,
    McpServer,
    Skill,
}

/// Origin of a plugin/customization entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginSource {
    Bundled,
    Installed,
    Project,
    Configured,
}

/// Non-secret metadata for an extension, MCP server, or skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDescriptor {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub kind: PluginKind,
    pub source: PluginSource,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
}

/// Request for `POST /exa.language_server_pb.LanguageServerService/GetAllPlugins`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetAllPluginsRequest {
    #[serde(default, alias = "workspaceUris")]
    pub workspace_uris: Vec<String>,
}

/// Response for `POST /exa.language_server_pb.LanguageServerService/GetAllPlugins`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetAllPluginsResponse {
    pub plugins: Vec<PluginDescriptor>,
}

/// Connection state of a configured MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerConnectionStatus {
    Connected,
    Connecting,
    Disconnected,
    Disabled,
    Error,
}

/// Non-secret status descriptor for an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerDescriptor {
    pub name: String,
    pub enabled: bool,
    pub status: McpServerConnectionStatus,
    pub tool_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Request for `POST /exa.language_server_pb.LanguageServerService/RefreshMcpServers`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshMcpServersRequest {
    #[serde(default, alias = "serverName", skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
}

/// Response for `POST /exa.language_server_pb.LanguageServerService/RefreshMcpServers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshMcpServersResponse {
    pub servers: Vec<McpServerDescriptor>,
}

/// Category of a managed Agent 206 process exposed as a sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidecarKind {
    Joshua,
    ExtensionWorker,
    McpServer,
    ManagedProcess,
}

/// Runtime status of a managed sidecar process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidecarStatus {
    Running,
    Starting,
    Stopped,
    Failed,
}

/// Non-secret descriptor of a managed Agent 206 sidecar process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarDescriptor {
    pub sidecar_id: String,
    pub name: String,
    pub kind: SidecarKind,
    pub enabled: bool,
    pub status: SidecarStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_path: Option<String>,
}

/// Request for `POST /exa.language_server_pb.LanguageServerService/GetSidecars`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSidecarsRequest {}

/// Response for `POST /exa.language_server_pb.LanguageServerService/GetSidecars`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSidecarsResponse {
    pub sidecars: Vec<SidecarDescriptor>,
}

/// One event record emitted by a managed sidecar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarEvent {
    pub cursor: u64,
    pub timestamp_ms: u64,
    pub level: String,
    pub event_type: String,
    pub message: String,
}

/// Request for `POST /exa.language_server_pb.LanguageServerService/GetSidecarEvents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSidecarEventsRequest {
    #[serde(alias = "sidecarId")]
    pub sidecar_id: String,
    #[serde(
        default,
        alias = "sinceCursor",
        deserialize_with = "deserialize_optional_u64_protojson",
        skip_serializing_if = "Option::is_none"
    )]
    pub since_cursor: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i32>,
}

/// ProtoJSON-compatible `Option<u64>` deserializer accepting `null`, JSON
/// non-negative integers, and quoted base-10 unsigned decimal strings (per the
/// ProtoJSON encoding of 64-bit integer fields).
fn deserialize_optional_u64_protojson<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptionalU64Visitor;

    impl<'de> de::Visitor<'de> for OptionalU64Visitor {
        type Value = Option<u64>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("null, a non-negative 64-bit integer, or a quoted unsigned integer")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }

        fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(Some(value))
        }

        fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            u64::try_from(value)
                .map(Some)
                .map_err(|_| de::Error::invalid_value(de::Unexpected::Signed(value), &self))
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(de::Error::invalid_value(de::Unexpected::Str(value), &self));
            }
            value
                .parse::<u64>()
                .map(Some)
                .map_err(|_| de::Error::invalid_value(de::Unexpected::Str(value), &self))
        }
    }

    deserializer.deserialize_option(OptionalU64Visitor)
}

/// Response for `POST /exa.language_server_pb.LanguageServerService/GetSidecarEvents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSidecarEventsResponse {
    pub events: Vec<SidecarEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<u64>,
}

/// Metadata for one log file produced by a sidecar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarLogFile {
    pub name: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at_ms: Option<u64>,
}

/// Request for `POST /exa.language_server_pb.LanguageServerService/ListSidecarLogFiles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSidecarLogFilesRequest {
    #[serde(alias = "sidecarId")]
    pub sidecar_id: String,
}

/// Response for `POST /exa.language_server_pb.LanguageServerService/ListSidecarLogFiles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSidecarLogFilesResponse {
    pub files: Vec<SidecarLogFile>,
}

/// Request payload carried inside the 5-byte Connect envelope for
/// `POST /exa.language_server_pb.LanguageServerService/GetSidecarLogs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSidecarLogsRequest {
    #[serde(alias = "sidecarId")]
    pub sidecar_id: String,
    #[serde(default, alias = "fileName", skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, alias = "tailLines", skip_serializing_if = "Option::is_none")]
    pub tail_lines: Option<u32>,
    #[serde(default)]
    pub follow: bool,
}

/// One streamed log chunk emitted inside a Connect data (`0x00`) envelope for
/// `GetSidecarLogs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarLogChunk {
    pub sidecar_id: String,
    pub seq: u64,
    pub timestamp_ms: u64,
    pub stream: String,
    pub line: String,
}
