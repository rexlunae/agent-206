//! One initialized MCP client session and the server process behind it.
//!
//! Supports tools, resources (`resources/list`, `resources/read`,
//! `resources/templates/list`), prompts (`prompts/list`, `prompts/get`),
//! server-initiated notifications (`INT-033`), and policy-gated sampling and
//! elicitation hooks.
use crate::{
    Launch, Limits, McpError,
    resources::{
        self, ElicitationAction, ElicitationHandler, ElicitationRequest, MessageRole, ModelHint,
        ModelPreferences, PromptOutput, ResourceReadOutput, ResourceTemplateInfo, SamplingHandler,
        SamplingMessage, SamplingRequest,
    },
    sse::ServerNotificationEvent,
};
use a206_core::{Ignore, McpPromptInfo, McpResourceInfo, McpToolInfo};
use rmcp::{
    ClientHandler, RoleClient, ServiceError, ServiceExt,
    model::{
        CallToolRequest, CallToolRequestParams, CancelledNotification, CancelledNotificationParam,
        ClientCapabilities, ClientConfig, ClientRequest, ContentBlock, ElicitRequestParams,
        ElicitResult, ElicitationAction as RmcpElicitationAction, ElicitationCapability, ErrorCode,
        ErrorData, FormElicitationCapability, PaginatedRequestParams, ProgressNotificationParam,
        RequestId, ResourceContents, ResourceUpdatedNotificationParam, Role, ServerResult,
        UrlElicitationCapability,
    },
    service::{
        NotificationContext, Peer, PeerRequestOptions, RequestContext,
        RunningServiceCancellationToken,
    },
    transport::IntoTransport,
};
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{broadcast, watch};

/// Pages of tool listings followed before a server is considered abusive.
const MAX_LISTING_PAGES: usize = 64;

/// Bounded capacity for server-initiated notification broadcast channels.
const NOTIFICATION_CHANNEL_CAPACITY: usize = 128;

/// Optional host callbacks for server-initiated `sampling/createMessage` and
/// `elicitation/create` requests (`INT-033`).
///
/// By default, both are absent: the client advertises neither capability,
/// refuses sampling requests, and declines elicitation requests.
#[derive(Clone, Default)]
pub struct SessionHooks {
    pub sampling: Option<Arc<dyn SamplingHandler>>,
    pub elicitation: Option<Arc<dyn ElicitationHandler>>,
}

struct SessionClientHandler {
    hooks: SessionHooks,
    notifications: broadcast::Sender<ServerNotificationEvent>,
}

impl SessionClientHandler {
    fn emit(&self, event: ServerNotificationEvent) {
        // No subscriber is currently listening; notifications are best-effort signals.
        self.notifications.send(event).ignore();
    }
}

#[expect(
    deprecated,
    reason = "rmcp marks MCP sampling and logging notifications deprecated under SEP-2577; INT-033 requires supporting them"
)]
impl ClientHandler for SessionClientHandler {
    fn get_info(&self) -> ClientConfig {
        let mut capabilities = ClientCapabilities::default();
        if self.hooks.sampling.is_some() {
            capabilities.sampling = Some(rmcp::model::SamplingCapability::default());
        }
        if self.hooks.elicitation.is_some() {
            capabilities.elicitation = Some(
                ElicitationCapability::new()
                    .with_form(FormElicitationCapability::new().with_schema_validation(true))
                    .with_url(UrlElicitationCapability::new()),
            );
        }
        ClientConfig::new(
            capabilities,
            rmcp::model::Implementation::new("agent206", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn create_message(
        &self,
        params: rmcp::model::CreateMessageRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<rmcp::model::CreateMessageResult, ErrorData> {
        let Some(handler) = &self.hooks.sampling else {
            return Err(ErrorData::method_not_found::<
                rmcp::model::CreateMessageRequestMethod,
            >());
        };
        let request = convert_sampling_request(params);
        let response = handler
            .create_message(request)
            .await
            .map_err(|err| ErrorData::new(ErrorCode::INVALID_REQUEST, err.to_string(), None))?;
        let rmcp_role = match response.role {
            MessageRole::User => Role::User,
            MessageRole::Assistant => Role::Assistant,
        };
        let text = match response.content {
            Content::Text(t) => t,
            other => serde_json::to_string(&other).unwrap_or_default(),
        };
        let mut result = rmcp::model::CreateMessageResult::new(
            rmcp::model::SamplingMessage::new(
                rmcp_role,
                rmcp::model::SamplingMessageContentBlock::text(text),
            ),
            response.model,
        );
        if let Some(stop_reason) = response.stop_reason {
            result = result.with_stop_reason(stop_reason);
        }
        Ok(result)
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let Some(handler) = &self.hooks.elicitation else {
            return Ok(ElicitResult::new(RmcpElicitationAction::Decline));
        };
        let converted = match request {
            ElicitRequestParams::FormElicitationParams {
                message,
                requested_schema,
                ..
            } => {
                let schema = serde_json::to_value(&requested_schema).map_err(|err| {
                    ErrorData::new(ErrorCode::INVALID_PARAMS, err.to_string(), None)
                })?;
                ElicitationRequest::Form { message, schema }
            }
            ElicitRequestParams::UrlElicitationParams {
                message,
                url,
                elicitation_id,
                ..
            } => ElicitationRequest::Url {
                message,
                url,
                elicitation_id,
            },
            _ => return Ok(ElicitResult::new(RmcpElicitationAction::Decline)),
        };
        let reply = handler
            .elicit(converted)
            .await
            .map_err(|err| ErrorData::new(ErrorCode::INVALID_REQUEST, err.to_string(), None))?;
        let action = match reply.action {
            ElicitationAction::Accept => RmcpElicitationAction::Accept,
            ElicitationAction::Decline => RmcpElicitationAction::Decline,
            ElicitationAction::Cancel => RmcpElicitationAction::Cancel,
        };
        let mut result = ElicitResult::new(action);
        if let Some(content) = reply.content {
            result = result.with_content(content);
        }
        Ok(result)
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.emit(ServerNotificationEvent::ToolsListChanged);
    }

    async fn on_resource_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.emit(ServerNotificationEvent::ResourcesListChanged);
    }

    async fn on_resource_updated(
        &self,
        params: ResourceUpdatedNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.emit(ServerNotificationEvent::ResourceUpdated { uri: params.uri });
    }

    async fn on_prompt_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.emit(ServerNotificationEvent::PromptsListChanged);
    }

    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        let token = match params.progress_token.0 {
            rmcp::model::NumberOrString::Number(n) => n.to_string(),
            rmcp::model::NumberOrString::String(s) => s.to_string(),
        };
        self.emit(ServerNotificationEvent::Progress {
            token,
            progress: params.progress,
            total: params.total,
            message: params.message,
        });
    }

    async fn on_logging_message(
        &self,
        params: rmcp::model::LoggingMessageNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        let level = serde_json::to_value(params.level)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "info".to_owned());
        self.emit(ServerNotificationEvent::LogMessage {
            level,
            logger: params.logger,
            data: params.data,
        });
    }

    async fn on_cancelled(
        &self,
        params: CancelledNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        let request_id = params.request_id.map(|id| match id {
            RequestId::Number(n) => n.to_string(),
            RequestId::String(s) => s.to_string(),
        });
        self.emit(ServerNotificationEvent::Cancelled {
            request_id,
            reason: params.reason,
        });
    }
}

#[expect(
    deprecated,
    reason = "rmcp marks MCP sampling types deprecated under SEP-2577; INT-033 requires supporting them"
)]
fn convert_sampling_request(params: rmcp::model::CreateMessageRequestParams) -> SamplingRequest {
    let messages = params
        .messages
        .into_iter()
        .map(|msg| {
            let block = match msg.content {
                rmcp::model::SamplingContent::Single(item) => convert_sampling_block(item),
                rmcp::model::SamplingContent::Multiple(items) => {
                    let combined = items
                        .into_iter()
                        .filter_map(|item| match convert_sampling_block(item) {
                            Content::Text(t) => Some(t),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    Content::Text(combined)
                }
            };
            SamplingMessage {
                role: msg.role.into(),
                content: block,
            }
        })
        .collect();
    let model_preferences = params.model_preferences.map(|prefs| ModelPreferences {
        hints: prefs
            .hints
            .unwrap_or_default()
            .into_iter()
            .map(|h| ModelHint { name: h.name })
            .collect(),
        cost_priority: prefs.cost_priority,
        speed_priority: prefs.speed_priority,
        intelligence_priority: prefs.intelligence_priority,
    });
    SamplingRequest {
        messages,
        model_preferences,
        system_prompt: params.system_prompt,
        max_tokens: params.max_tokens,
        temperature: params.temperature,
        stop_sequences: params.stop_sequences.unwrap_or_default(),
    }
}

#[expect(
    deprecated,
    reason = "rmcp marks MCP sampling types deprecated under SEP-2577; INT-033 requires supporting them"
)]
fn convert_sampling_block(block: rmcp::model::SamplingMessageContentBlock) -> Content {
    match block {
        rmcp::model::SamplingMessageContentBlock::Text(t) => Content::Text(t.text),
        rmcp::model::SamplingMessageContentBlock::Image(img) => Content::Image {
            mime_type: img.mime_type,
            data: img.data,
        },
        rmcp::model::SamplingMessageContentBlock::Audio(aud) => Content::Audio {
            mime_type: aud.mime_type,
            data: aud.data,
        },
        _ => Content::Unsupported,
    }
}

/// A connected server. Dropping it ends the session and stops its process.
pub struct Session {
    peer: Peer<RoleClient>,
    /// Ends the session loop; the first stop takes it.
    cancel: Mutex<Option<RunningServiceCancellationToken>>,
    /// Becomes true when the session loop ends, for any reason.
    closed: watch::Receiver<bool>,
    /// Owns the server's process group.
    process: Option<Launch>,
    server: Option<String>,
    /// Initial tool snapshot (kept immutable for `&[McpToolInfo]` callers).
    tools: Vec<McpToolInfo>,
    /// Live tool listing updated on `refresh_tools()` / list-change notices.
    live_tools: Mutex<Vec<McpToolInfo>>,
    /// Bounded read-only resource summary updated on connect / `list_resources()`.
    resources: Mutex<Vec<McpResourceInfo>>,
    /// Bounded read-only prompt summary updated on connect / `list_prompts()`.
    prompts: Mutex<Vec<McpPromptInfo>>,
    /// Why the startup resource or prompt listing failed; the tools are
    /// unaffected. Taken once by [`Session::take_catalog_failures`].
    catalog_failures: Mutex<CatalogFailures>,
    /// Broadcast channel for server-initiated MCP notifications (`INT-033`).
    notifications: broadcast::Sender<ServerNotificationEvent>,
    /// Receives what the server announced while the session was starting,
    /// before anyone could subscribe. Taken once by
    /// [`Session::take_startup_invalidations`].
    startup_notifications: Mutex<Option<broadcast::Receiver<ServerNotificationEvent>>>,
    limits: Limits,
}

/// Optional catalogs a server advertised but whose startup listing failed.
/// A failed catalog never ends the session: its tools remain usable.
#[derive(Debug, Default)]
pub struct CatalogFailures {
    pub resources: Option<McpError>,
    pub prompts: Option<McpError>,
}

/// What a tool returned. Every field is untrusted server output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// The server reported the call as failed; `content` describes why.
    pub is_error: bool,
    pub content: Vec<Content>,
    /// Structured JSON result, when the tool declares one.
    pub structured: Option<serde_json::Value>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Content {
    Text(String),
    Image {
        mime_type: String,
        /// Base64, as the server sent it.
        data: String,
    },
    Audio {
        mime_type: String,
        data: String,
    },
    Resource {
        uri: String,
        mime_type: Option<String>,
        /// Absent for binary resources.
        text: Option<String>,
    },
    Link {
        uri: String,
        name: String,
        description: Option<String>,
    },
    /// A content type this client does not understand yet.
    Unsupported,
}

/// A listing's items, or none with its failure kept in `failure`.
fn catalog<T>(listed: Result<Vec<T>, McpError>, failure: &mut Option<McpError>) -> Vec<T> {
    match listed {
        Ok(items) => items,
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "MCP catalog listing failed at startup; its tools stay available"
            );
            *failure = Some(error);
            Vec::new()
        }
    }
}

impl Session {
    /// Initialize a session over `transport` and list the server's tools
    /// (plus resources and prompts when advertised in server capabilities).
    /// `process` is the server process behind the transport, if any.
    pub async fn start<T, E, A>(
        transport: T,
        process: Option<Launch>,
        limits: Limits,
    ) -> Result<Self, McpError>
    where
        T: IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        Self::start_with_hooks(transport, process, limits, SessionHooks::default()).await
    }

    /// Like [`Self::start`], attaching optional policy-gated sampling and
    /// user-bridged elicitation hooks (`INT-033`).
    pub async fn start_with_hooks<T, E, A>(
        transport: T,
        process: Option<Launch>,
        limits: Limits,
        hooks: SessionHooks,
    ) -> Result<Self, McpError>
    where
        T: IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let (notifications, startup_notifications) =
            broadcast::channel(NOTIFICATION_CHANNEL_CAPACITY);
        let handler = SessionClientHandler {
            hooks,
            notifications: notifications.clone(),
        };
        let operation = async {
            let service = handler
                .serve(transport)
                .await
                .map_err(|error| McpError::Initialize(Box::new(error)))?;
            let peer = service.peer();
            // Each catalog is discovered only when the server negotiated it:
            // a resource-only server answers `tools/list` with an error.
            let has_tools = service
                .peer_info()
                .is_some_and(|info| info.capabilities.tools.is_some());
            let tools = if has_tools {
                list_tools(peer, &limits).await?
            } else {
                Vec::new()
            };
            Ok::<_, McpError>((service, tools))
        };
        let (service, tools) = tokio::time::timeout(limits.connect_timeout, operation)
            .await
            .map_err(McpError::Timeout)??;
        // Resources and prompts are optional: a failed or oversized listing
        // is recorded for the caller, never a reason to discard the tools.
        let capabilities = service.peer_info().map(|info| info.capabilities.clone());
        let has_resources = capabilities.as_ref().is_some_and(|c| c.resources.is_some());
        let has_prompts = capabilities.as_ref().is_some_and(|c| c.prompts.is_some());
        let mut failures = CatalogFailures::default();
        let initial_resources = if has_resources {
            let listed = tokio::time::timeout(
                limits.connect_timeout,
                resources::list_resources(service.peer(), &limits),
            )
            .await
            .map_err(McpError::Timeout)
            .and_then(|listed| listed);
            catalog(listed, &mut failures.resources)
        } else {
            Vec::new()
        };
        let initial_prompts = if has_prompts {
            let listed = tokio::time::timeout(
                limits.connect_timeout,
                resources::list_prompts(service.peer(), &limits),
            )
            .await
            .map_err(McpError::Timeout)
            .and_then(|listed| listed);
            catalog(listed, &mut failures.prompts)
        } else {
            Vec::new()
        };
        let server = service
            .peer_info()
            .and_then(|info| info.server_info.clone())
            .map(|server| format!("{} {}", server.name, server.version));
        let peer = service.peer().clone();
        let cancel = Mutex::new(Some(service.cancellation_token()));
        let (closed_tx, closed) = watch::channel(false);
        // Detached on purpose: the task ends with the session loop, which ends
        // when the server exits, its pipe closes, or `stop` (also run on drop).
        tokio::spawn(async move {
            if let Err(error) = service.waiting().await {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "MCP session task failed"
                );
            }
            closed_tx.send_replace(true);
        });
        Ok(Self {
            peer,
            cancel,
            closed,
            process,
            server,
            live_tools: Mutex::new(tools.clone()),
            tools,
            resources: Mutex::new(initial_resources),
            prompts: Mutex::new(initial_prompts),
            catalog_failures: Mutex::new(failures),
            notifications,
            startup_notifications: Mutex::new(Some(startup_notifications)),
            limits,
        })
    }

    /// Name and version the server reported; untrusted display text.
    pub fn server(&self) -> Option<&str> {
        self.server.as_deref()
    }

    /// Initial tool listing discovered during session startup.
    pub fn tools(&self) -> &[McpToolInfo] {
        &self.tools
    }

    /// Live tool listing (reflects refreshes after `notifications/tools/list_changed`).
    pub fn current_tools(&self) -> Vec<McpToolInfo> {
        self.live_tools
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| self.tools.clone())
    }

    /// Cached read-only summary of advertised resources (`INT-033`).
    pub fn resources(&self) -> Vec<McpResourceInfo> {
        self.resources
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Cached read-only summary of advertised prompts (`INT-033`).
    pub fn prompts(&self) -> Vec<McpPromptInfo> {
        self.prompts
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Why the startup resource or prompt listing failed, if it did. The
    /// affected summary is empty, the session and its tools are intact, and
    /// [`Self::list_resources`] / [`Self::list_prompts`] report the same
    /// error again. Returned once; later calls are empty.
    pub fn take_catalog_failures(&self) -> CatalogFailures {
        self.catalog_failures
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }

    /// Catalog changes the server announced while the session was starting,
    /// before any subscriber existed, as at most one event per catalog. Call
    /// it after [`Self::subscribe_notifications`] so nothing falls between
    /// the two, then refresh each catalog named: the startup listing may
    /// predate the change. Returned once; later calls are empty.
    pub fn take_startup_invalidations(&self) -> Vec<ServerNotificationEvent> {
        let Some(mut startup) = self
            .startup_notifications
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
        else {
            return Vec::new();
        };
        let (mut tools, mut resources, mut prompts) = (false, false, false);
        loop {
            match startup.try_recv() {
                Ok(ServerNotificationEvent::ToolsListChanged) => tools = true,
                Ok(ServerNotificationEvent::ResourcesListChanged) => resources = true,
                Ok(ServerNotificationEvent::PromptsListChanged) => prompts = true,
                Ok(_) => {}
                // Some were dropped unseen, so any catalog may have changed.
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    (tools, resources, prompts) = (true, true, true);
                }
                Err(
                    broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed,
                ) => break,
            }
        }
        [
            (tools, ServerNotificationEvent::ToolsListChanged),
            (resources, ServerNotificationEvent::ResourcesListChanged),
            (prompts, ServerNotificationEvent::PromptsListChanged),
        ]
        .into_iter()
        .filter_map(|(changed, event)| changed.then_some(event))
        .collect()
    }

    /// Subscribe to server-initiated MCP notifications (`tools/list_changed`,
    /// `resources/list_changed`, `prompts/list_changed`, `progress`, `message`).
    pub fn subscribe_notifications(&self) -> broadcast::Receiver<ServerNotificationEvent> {
        self.notifications.subscribe()
    }

    /// Re-fetch `tools/list` from the server and update the live tool cache.
    pub async fn refresh_tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        let refreshed = tokio::time::timeout(
            self.limits.connect_timeout,
            list_tools(&self.peer, &self.limits),
        )
        .await
        .map_err(McpError::Timeout)??;
        if let Ok(mut guard) = self.live_tools.lock() {
            *guard = refreshed.clone();
        }
        Ok(refreshed)
    }

    /// List resources (`resources/list`) and update the cached summary (`INT-033`).
    pub async fn list_resources(&self) -> Result<Vec<McpResourceInfo>, McpError> {
        let listed = tokio::time::timeout(
            self.limits.connect_timeout,
            resources::list_resources(&self.peer, &self.limits),
        )
        .await
        .map_err(McpError::Timeout)??;
        if let Ok(mut guard) = self.resources.lock() {
            *guard = listed.clone();
        }
        Ok(listed)
    }

    /// List resource URI templates (`resources/templates/list`) (`INT-033`).
    pub async fn list_resource_templates(&self) -> Result<Vec<ResourceTemplateInfo>, McpError> {
        tokio::time::timeout(
            self.limits.connect_timeout,
            resources::list_resource_templates(&self.peer, &self.limits),
        )
        .await
        .map_err(McpError::Timeout)?
    }

    /// Read one resource (`resources/read`) with bounded output size (`INT-033`).
    pub async fn read_resource(
        &self,
        uri: &str,
        timeout: Option<Duration>,
    ) -> Result<ResourceReadOutput, McpError> {
        resources::read_resource(&self.peer, uri, &self.limits, timeout).await
    }

    /// List prompts (`prompts/list`) and update the cached summary (`INT-033`).
    pub async fn list_prompts(&self) -> Result<Vec<McpPromptInfo>, McpError> {
        let listed = tokio::time::timeout(
            self.limits.connect_timeout,
            resources::list_prompts(&self.peer, &self.limits),
        )
        .await
        .map_err(McpError::Timeout)??;
        if let Ok(mut guard) = self.prompts.lock() {
            *guard = listed.clone();
        }
        Ok(listed)
    }

    /// Fetch a rendered prompt (`prompts/get`) with bounded output size (`INT-033`).
    pub async fn get_prompt(
        &self,
        name: &str,
        arguments: Option<serde_json::Map<String, serde_json::Value>>,
        timeout: Option<Duration>,
    ) -> Result<PromptOutput, McpError> {
        resources::get_prompt(&self.peer, name, arguments, &self.limits, timeout, content).await
    }

    /// The session has ended: the server exited, its pipe closed or it was stopped.
    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Resolves once the session has ended.
    pub fn closed(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut closed = self.closed.clone();
        async move {
            // An error means the watcher is gone, which also means the loop ended.
            let _ended = closed.wait_for(|closed| *closed).await.is_ok();
        }
    }

    /// Call a tool the server advertised. Authorization happens before this,
    /// in [`crate::authorize`]; this only bounds time and output.
    pub async fn call(
        &self,
        tool: &str,
        arguments: serde_json::Map<String, serde_json::Value>,
        timeout: Option<Duration>,
    ) -> Result<ToolOutput, McpError> {
        self.call_until(tool, arguments, timeout, std::future::pending())
            .await
    }

    /// [`Self::call`], cancelled with [`McpError::Revoked`] if `revoked`
    /// resolves first. A cancelled or timed-out call is also cancelled at the
    /// server, and so is a call whose future is dropped before it finishes
    /// ([`McpError::Abandoned`] is the reason the server is given); its
    /// result, if any, is discarded.
    pub async fn call_until(
        &self,
        tool: &str,
        arguments: serde_json::Map<String, serde_json::Value>,
        timeout: Option<Duration>,
        revoked: impl Future<Output = ()>,
    ) -> Result<ToolOutput, McpError> {
        let known = self
            .live_tools
            .lock()
            .map(|guard| guard.iter().any(|t| t.name == tool))
            .unwrap_or_else(|_| self.tools.iter().any(|t| t.name == tool));
        if !known {
            return Err(McpError::UnknownTool);
        }
        let params = CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments);
        // One deadline covers sending, which blocks if the server stops
        // reading, and waiting for the reply.
        let deadline = tokio::time::Instant::now() + timeout.unwrap_or(self.limits.call_timeout);
        // Cancels the request at the server if this future is dropped while
        // it is outstanding.
        let mut sent = Outstanding {
            session: self,
            id: None,
        };
        let outcome = {
            let call = async {
                let request = self
                    .peer
                    .send_cancellable_request(
                        ClientRequest::CallToolRequest(CallToolRequest::new(params)),
                        PeerRequestOptions::no_options(),
                    )
                    .await
                    .map_err(McpError::Service)?;
                sent.id = Some(request.id.clone());
                request.await_response().await.map_err(McpError::Service)
            };
            tokio::select! {
                response = tokio::time::timeout_at(deadline, call) => {
                    response.map_err(McpError::Timeout).and_then(|response| response)
                }
                () = revoked => Err(McpError::Revoked),
            }
        };
        let id = sent.id.take();
        let response = match outcome {
            Err(error @ (McpError::Timeout(_) | McpError::Revoked)) => {
                if let Some(id) = id {
                    self.cancel_request(id, &error);
                }
                return Err(error);
            }
            outcome => outcome?,
        };
        // Follow-up rounds and server-side tasks need client features this
        // client does not offer, so a conforming server never sends them.
        let ServerResult::CallToolResult(result) = response else {
            return Err(McpError::Service(ServiceError::UnexpectedResponse));
        };
        let size = serde_json::to_vec(&result.content)
            .map_err(McpError::Schema)?
            .len()
            + result
                .structured_content
                .as_ref()
                .map(|v| serde_json::to_vec(v).map(|b| b.len()))
                .transpose()
                .map_err(McpError::Schema)?
                .unwrap_or(0);
        if size > self.limits.max_output_bytes {
            return Err(McpError::OutputTooLarge {
                limit: self.limits.max_output_bytes,
            });
        }
        Ok(ToolOutput {
            is_error: result.is_error.unwrap_or(false),
            content: result.content.into_iter().map(content).collect(),
            structured: result.structured_content,
        })
    }

    /// Tell the server to stop work on an abandoned request, without waiting:
    /// a server that stopped reading must not delay the caller's result.
    fn cancel_request(&self, id: RequestId, reason: &McpError) {
        let notification = CancelledNotification::new(CancelledNotificationParam::new(
            Some(id),
            Some(reason.to_string()),
        ));
        let peer = self.peer.clone();
        // Dropped outside any runtime, as when the caller's runtime shuts
        // down: nothing could deliver the notice, and the session loop
        // ends with its runtime.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // Detached on purpose: the send ends when delivered or when the
        // session loop ends, which `stop` (also run on drop) forces.
        runtime.spawn(async move {
            if let Err(error) = peer.send_notification(notification.into()).await {
                // The call already failed for its caller; a server that cannot
                // hear the cancellation has exited or broken its pipe.
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "MCP cancellation not delivered"
                );
            }
        });
    }

    /// End the session now, stopping the server and failing in-flight calls.
    pub fn stop(&self) {
        if let Some(cancel) = self.cancel.lock().ok().and_then(|mut cancel| cancel.take()) {
            cancel.cancel();
        }
        if let Some(process) = &self.process {
            process.kill();
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A request the server has been sent and not yet answered. Dropping it with
/// the ID still set, which happens only when the caller drops the call,
/// cancels the request at the server.
struct Outstanding<'a> {
    session: &'a Session,
    id: Option<RequestId>,
}
impl Drop for Outstanding<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.session.cancel_request(id, &McpError::Abandoned);
        }
    }
}

async fn list_tools(
    peer: &Peer<RoleClient>,
    limits: &Limits,
) -> Result<Vec<McpToolInfo>, McpError> {
    let mut tools = vec![];
    let mut bytes = 0;
    let mut cursor = None;
    for _ in 0..MAX_LISTING_PAGES {
        let mut params = PaginatedRequestParams::default();
        params.cursor = cursor;
        let page = peer
            .list_tools(Some(params))
            .await
            .map_err(McpError::Service)?;
        for tool in page.tools {
            if tools.len() == limits.max_tools {
                return Err(McpError::TooManyTools {
                    limit: limits.max_tools,
                });
            }
            let input_schema =
                serde_json::to_string(&*tool.input_schema).map_err(McpError::Schema)?;
            let info = McpToolInfo {
                name: tool.name.into_owned(),
                title: tool.title,
                description: tool.description.map(|d| d.into_owned()),
                input_schema,
            };
            bytes += info.name.len()
                + info.input_schema.len()
                + info.title.as_ref().map_or(0, String::len)
                + info.description.as_ref().map_or(0, String::len);
            if bytes > limits.max_listing_bytes {
                return Err(McpError::ListingTooLarge {
                    limit: limits.max_listing_bytes,
                });
            }
            tools.push(info);
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(tools);
        }
    }
    Err(McpError::TooManyTools {
        limit: limits.max_tools,
    })
}

fn content(block: ContentBlock) -> Content {
    match block {
        ContentBlock::Text(text) => Content::Text(text.text),
        ContentBlock::Image(image) => Content::Image {
            mime_type: image.mime_type,
            data: image.data,
        },
        ContentBlock::Audio(audio) => Content::Audio {
            mime_type: audio.mime_type,
            data: audio.data,
        },
        ContentBlock::Resource(resource) => match resource.resource {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => Content::Resource {
                uri,
                mime_type,
                text: Some(text),
            },
            ResourceContents::BlobResourceContents { uri, mime_type, .. } => Content::Resource {
                uri,
                mime_type,
                text: None,
            },
            _ => Content::Unsupported,
        },
        ContentBlock::ResourceLink(link) => Content::Link {
            uri: link.uri,
            name: link.name,
            description: link.description,
        },
        _ => Content::Unsupported,
    }
}
