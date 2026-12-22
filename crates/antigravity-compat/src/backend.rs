//! Decoupled async backend trait implemented by gateway glue code.
//!
//! `crates/antigravity-compat` has zero dependency on `crates/runtime`. Any
//! runtime integration implements [`CompatBackend`] and hands an
//! `Arc<dyn CompatBackend>` to [`crate::router::build_router`].

use crate::proto::{
    ConversationMetadata, GetSidecarEventsResponse, GetSidecarLogsRequest, McpServerDescriptor,
    PluginDescriptor, SidecarDescriptor, SidecarLogChunk, SidecarLogFile,
};
use a206_core::{ErrorReport, ModelKey};
use async_trait::async_trait;
use futures_util::Stream;
use std::pin::Pin;

/// Stream of sidecar log chunks returned by [`CompatBackend::stream_sidecar_logs`].
pub type LogChunkStream = Pin<Box<dyn Stream<Item = Result<SidecarLogChunk, ErrorReport>> + Send>>;

/// Non-secret gateway health status reported by the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthStatus {
    pub version: String,
    pub gateway_ready: bool,
}

/// One API-discovered model entry from the live provider catalog.
///
/// Never populate this from hardcoded model names, limits, or prices; it must
/// reflect live provider API discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogModel {
    pub key: ModelKey,
    pub display_name: String,
    pub aliases: Vec<String>,
}

/// Validated parameters passed to [`CompatBackend::create_conversation`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateConversationParams {
    pub title: Option<String>,
    pub prompt: Option<String>,
    pub workspace_uris: Vec<String>,
    pub model: Option<ModelKey>,
    pub group_id: Option<String>,
    pub tags: Vec<String>,
}

/// Validated query parameters passed to [`CompatBackend::list_conversations`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListConversationsParams {
    pub page_size: u32,
    pub page_token: Option<String>,
    pub include_archived: bool,
    pub starred_only: bool,
    pub tag: Option<String>,
    pub group_id: Option<String>,
}

/// Paginated conversation slice returned by [`CompatBackend::list_conversations`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListConversationsResult {
    pub conversations: Vec<ConversationMetadata>,
    pub next_page_token: Option<String>,
    pub total_size: usize,
}

/// Normalized partial patch produced after validating `update_mask` semantics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationPatch {
    pub title: Option<String>,
    pub archived: Option<bool>,
    pub starred: Option<bool>,
    pub tags: Option<Vec<String>>,
    /// `None` leaves the group unchanged; `Some(None)` clears it;
    /// `Some(Some(id))` sets it.
    pub group_id: Option<Option<String>>,
}

/// Validated parameters passed to [`CompatBackend::update_conversation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateConversationParams {
    pub conversation_id: String,
    pub patch: ConversationPatch,
}

/// Async backend contract backing the Antigravity Connect HTTP+JSON router.
#[async_trait]
pub trait CompatBackend: Send + Sync {
    /// Returns `true` when running inside a sealed environment (`ENV-007`).
    ///
    /// Every request to the compatibility router is refused with Connect
    /// `failed_precondition` when this returns `true`.
    async fn is_sealed_environment(&self) -> bool;

    /// Returns non-secret gateway health information for `GET /healthz`.
    async fn health(&self) -> Result<HealthStatus, ErrorReport>;

    /// Verifies a bearer token for non-loopback HTTPS mode against the gateway's
    /// TOTP/vault-broker-authenticated session store.
    async fn verify_remote_session(&self, bearer_token: &str) -> Result<bool, ErrorReport>;

    /// Returns the live API-discovered model catalog for alias resolution.
    async fn list_models(&self) -> Result<Vec<CatalogModel>, ErrorReport>;

    // --- product.v1.ConversationService ---

    async fn create_conversation(
        &self,
        params: CreateConversationParams,
    ) -> Result<ConversationMetadata, ErrorReport>;

    async fn list_conversations(
        &self,
        params: ListConversationsParams,
    ) -> Result<ListConversationsResult, ErrorReport>;

    async fn get_conversation(
        &self,
        conversation_id: &str,
    ) -> Result<ConversationMetadata, ErrorReport>;

    async fn update_conversation(
        &self,
        params: UpdateConversationParams,
    ) -> Result<ConversationMetadata, ErrorReport>;

    async fn delete_conversation(&self, conversation_id: &str) -> Result<(), ErrorReport>;

    // --- exa.language_server_pb.LanguageServerService (read-only inspection) ---

    async fn get_all_plugins(
        &self,
        workspace_uris: &[String],
    ) -> Result<Vec<PluginDescriptor>, ErrorReport>;

    async fn refresh_mcp_servers(
        &self,
        server_name: Option<&str>,
    ) -> Result<Vec<McpServerDescriptor>, ErrorReport>;

    async fn get_sidecars(&self) -> Result<Vec<SidecarDescriptor>, ErrorReport>;

    async fn get_sidecar_events(
        &self,
        sidecar_id: &str,
        since_cursor: Option<u64>,
        limit: u32,
    ) -> Result<GetSidecarEventsResponse, ErrorReport>;

    async fn list_sidecar_log_files(
        &self,
        sidecar_id: &str,
    ) -> Result<Vec<SidecarLogFile>, ErrorReport>;

    async fn stream_sidecar_logs(
        &self,
        params: GetSidecarLogsRequest,
    ) -> Result<LogChunkStream, ErrorReport>;
}
