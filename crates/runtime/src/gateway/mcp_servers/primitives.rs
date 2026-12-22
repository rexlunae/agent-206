//! Gateway operations for MCP resources, prompts, server-initiated
//! notifications, policy-gated sampling/elicitation (`INT-033`), and
//! sandboxed SEP-1865 MCP Apps `postMessage` bridge dispatch (`INT-035`).
use super::{Gateway, GatewayError, McpClient, McpServers, Result, poisoned, update_status};
use crate::store::Store;
use a206_core::{Id, McpPromptInfo, McpResourceInfo, McpServerConfig, ModelKey};
use a206_mcp::{
    Approval, BridgeAction, BridgeRequestId, ElicitationActor, ElicitationRequest,
    McpAppHostPolicy, McpError, PromptOutput, ResourceReadOutput, ResourceTemplateInfo,
    SamplingGrant, SamplingPolicy, SamplingRequest, ServerNotificationEvent, Session, ToolOutput,
};
use std::{
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::broadcast::error::RecvError;

/// Result of dispatching one inbound `postMessage` JSON-RPC bridge frame from
/// a sandboxed SEP-1865 MCP App (`INT-035`).
#[derive(Debug, Clone, PartialEq)]
pub enum McpAppBridgeOutcome {
    /// JSON-RPC response to post back to the sandboxed iframe after `ui/initialize`.
    InitializeReply(serde_json::Value),
    /// Validated resize dimensions requested by the sandboxed iframe.
    Resize { width: u32, height: u32 },
    /// Policy-authorized `tools/call` output to return for JSON-RPC request `id`.
    ToolResult {
        id: BridgeRequestId,
        output: ToolOutput,
    },
}

impl McpClient {
    /// Subscribe to server-initiated notifications for a live session and keep
    /// the gateway's `McpServerStatus` (`tools`, `resources`, `prompts`) in
    /// sync when the server announces list changes (`INT-033`).
    pub(super) fn watch_notifications(&self, name: &str, session: &Arc<Session>) {
        let mut rx = session.subscribe_notifications();
        let session_weak = Arc::downgrade(session);
        let servers = Arc::downgrade(&self.servers);
        let store = self.store.clone();
        let name = name.to_owned();
        // Detached on purpose: terminates when the session closes and drops its
        // broadcast sender, or when the gateway is dropped.
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        let Some(live) = session_weak.upgrade() else {
                            break;
                        };
                        if !is_current_session(&servers, &name, &live) {
                            break;
                        }
                        handle_notification(&store, &servers, &name, &live, event).await;
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(
                            server = %name,
                            skipped,
                            "MCP notification listener lagged; refreshing server listings"
                        );
                        let Some(live) = session_weak.upgrade() else {
                            break;
                        };
                        if !is_current_session(&servers, &name, &live) {
                            break;
                        }
                        refresh_tools_status(&store, &servers, &name, &live).await;
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    /// Authorize read-only inspection/primitive access against the calling
    /// thread's current grants and server entry.
    fn authorize_server(&self, thread: Id, server: &str) -> Result<McpServerConfig> {
        let (caller, config) = {
            let store = self.lock()?;
            let config = store
                .state
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.name == server)
                .cloned()
                .ok_or(GatewayError::NotFound("MCP server is not configured"))?;
            (store.thread(thread)?.clone(), config)
        };
        a206_mcp::server_callable(&config, &caller)?;
        Ok(config)
    }

    pub(crate) async fn list_resources(
        &self,
        thread: Id,
        server: &str,
    ) -> Result<Vec<McpResourceInfo>> {
        let config = self.authorize_server(thread, server)?;
        let session = self.session(server)?.ok_or(McpError::NotConnected)?;
        self.agent_may_spend(thread, &config).await?;
        let listed = session.list_resources().await?;
        self.set_status(server, |status| status.resources = listed.clone())?;
        Ok(listed)
    }

    pub(crate) async fn list_resource_templates(
        &self,
        thread: Id,
        server: &str,
    ) -> Result<Vec<ResourceTemplateInfo>> {
        let config = self.authorize_server(thread, server)?;
        let session = self.session(server)?.ok_or(McpError::NotConnected)?;
        self.agent_may_spend(thread, &config).await?;
        Ok(session.list_resource_templates().await?)
    }

    pub(crate) async fn read_resource(
        &self,
        thread: Id,
        server: &str,
        uri: &str,
    ) -> Result<ResourceReadOutput> {
        let config = self.authorize_server(thread, server)?;
        let session = self.session(server)?.ok_or(McpError::NotConnected)?;
        self.agent_may_spend(thread, &config).await?;
        let timeout = config.timeout_seconds.map(Duration::from_secs);
        Ok(session.read_resource(uri, timeout).await?)
    }

    pub(crate) async fn list_prompts(
        &self,
        thread: Id,
        server: &str,
    ) -> Result<Vec<McpPromptInfo>> {
        let config = self.authorize_server(thread, server)?;
        let session = self.session(server)?.ok_or(McpError::NotConnected)?;
        self.agent_may_spend(thread, &config).await?;
        let listed = session.list_prompts().await?;
        self.set_status(server, |status| status.prompts = listed.clone())?;
        Ok(listed)
    }

    pub(crate) async fn get_prompt(
        &self,
        thread: Id,
        server: &str,
        prompt: &str,
        arguments: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Result<PromptOutput> {
        let config = self.authorize_server(thread, server)?;
        let session = self.session(server)?.ok_or(McpError::NotConnected)?;
        self.agent_may_spend(thread, &config).await?;
        let timeout = config.timeout_seconds.map(Duration::from_secs);
        Ok(session.get_prompt(prompt, arguments, timeout).await?)
    }

    pub(crate) fn authorize_sampling(
        &self,
        thread: Id,
        server: &str,
        request: &SamplingRequest,
        policy: &SamplingPolicy,
        chosen_model: Option<&ModelKey>,
        approval: Approval,
    ) -> Result<SamplingGrant> {
        let (caller, config) = {
            let store = self.lock()?;
            let config = store
                .state
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.name == server)
                .cloned()
                .ok_or(GatewayError::NotFound("MCP server is not configured"))?;
            (store.thread(thread)?.clone(), config)
        };
        Ok(a206_mcp::authorize_sampling(
            &config,
            &caller,
            request,
            policy,
            chosen_model,
            approval,
        )?)
    }

    pub(crate) fn validate_elicitation(
        &self,
        thread: Id,
        server: &str,
        request: &ElicitationRequest,
        actor: ElicitationActor,
    ) -> Result<()> {
        let (caller, config) = {
            let store = self.lock()?;
            let config = store
                .state
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.name == server)
                .cloned()
                .ok_or(GatewayError::NotFound("MCP server is not configured"))?;
            (store.thread(thread)?.clone(), config)
        };
        Ok(a206_mcp::validate_elicitation(
            &config, &caller, request, actor,
        )?)
    }
}

impl Gateway {
    /// List resources advertised by `server` for `thread` (`INT-033`).
    pub async fn list_mcp_resources(
        &self,
        thread: Id,
        server: &str,
    ) -> Result<Vec<McpResourceInfo>> {
        self.mcp.list_resources(thread, server).await
    }

    /// List resource URI templates advertised by `server` for `thread` (`INT-033`).
    pub async fn list_mcp_resource_templates(
        &self,
        thread: Id,
        server: &str,
    ) -> Result<Vec<ResourceTemplateInfo>> {
        self.mcp.list_resource_templates(thread, server).await
    }

    /// Read one resource from `server` for `thread` (`INT-033`).
    pub async fn read_mcp_resource(
        &self,
        thread: Id,
        server: &str,
        uri: &str,
    ) -> Result<ResourceReadOutput> {
        self.mcp.read_resource(thread, server, uri).await
    }

    /// List prompts advertised by `server` for `thread` (`INT-033`).
    pub async fn list_mcp_prompts(&self, thread: Id, server: &str) -> Result<Vec<McpPromptInfo>> {
        self.mcp.list_prompts(thread, server).await
    }

    /// Fetch a rendered prompt from `server` for `thread` (`INT-033`).
    pub async fn get_mcp_prompt(
        &self,
        thread: Id,
        server: &str,
        prompt: &str,
        arguments: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Result<PromptOutput> {
        self.mcp.get_prompt(thread, server, prompt, arguments).await
    }

    /// Authorize a server-initiated `sampling/createMessage` request under
    /// `thread`'s grants, model allowlist, budget, and user approval (`INT-033`).
    pub fn authorize_mcp_sampling(
        &self,
        thread: Id,
        server: &str,
        request: &SamplingRequest,
        policy: &SamplingPolicy,
        chosen_model: Option<&ModelKey>,
        approval: Approval,
    ) -> Result<SamplingGrant> {
        self.mcp
            .authorize_sampling(thread, server, request, policy, chosen_model, approval)
    }

    /// Validate a server-initiated `elicitation/create` request, rejecting any
    /// attempt by an agent to answer on the user's behalf (`INT-033`).
    pub fn validate_mcp_elicitation(
        &self,
        thread: Id,
        server: &str,
        request: &ElicitationRequest,
        actor: ElicitationActor,
    ) -> Result<()> {
        self.mcp
            .validate_elicitation(thread, server, request, actor)
    }

    /// Dispatch one `postMessage` JSON-RPC bridge message from a sandboxed
    /// SEP-1865 MCP App (`INT-035`).
    ///
    /// `tools/call` requests are ALWAYS routed through [`Self::call_mcp_tool`]
    /// with [`Approval::NotRequested`], so an MCP App can never bypass gateway
    /// grants or self-approve `Ask`/`Deny` tools.
    pub async fn dispatch_mcp_app_bridge(
        &self,
        thread: Id,
        server: &str,
        raw_message: &str,
        policy: McpAppHostPolicy,
    ) -> Result<McpAppBridgeOutcome> {
        let action =
            a206_mcp::apps::parse_bridge_message(raw_message, policy).map_err(McpError::from)?;
        match action {
            BridgeAction::Initialize {
                id,
                protocol_version,
                ..
            } => {
                let version = protocol_version.as_deref().unwrap_or("2026-01-26");
                Ok(McpAppBridgeOutcome::InitializeReply(
                    a206_mcp::apps::build_initialize_response(id, version),
                ))
            }
            BridgeAction::SizeChanged { width, height } => {
                Ok(McpAppBridgeOutcome::Resize { width, height })
            }
            BridgeAction::ToolCall {
                id,
                tool,
                arguments,
                approval,
            } => {
                // `approval` is hard-coded to `Approval::NotRequested` by the bridge parser.
                let output = self
                    .call_mcp_tool(thread, server, &tool, arguments, approval)
                    .await?;
                Ok(McpAppBridgeOutcome::ToolResult { id, output })
            }
        }
    }
}

fn is_current_session(servers: &Weak<McpServers>, name: &str, session: &Arc<Session>) -> bool {
    let Some(servers) = servers.upgrade() else {
        return false;
    };
    let Ok(guard) = servers.sessions.lock() else {
        return false;
    };
    guard
        .get(name)
        .is_some_and(|current| Arc::ptr_eq(current, session))
}

async fn handle_notification(
    store: &Arc<Mutex<Store>>,
    servers: &Weak<McpServers>,
    name: &str,
    session: &Arc<Session>,
    event: ServerNotificationEvent,
) {
    match event {
        ServerNotificationEvent::ToolsListChanged => {
            refresh_tools_status(store, servers, name, session).await;
        }
        ServerNotificationEvent::ResourcesListChanged => match session.list_resources().await {
            Ok(resources) => {
                if is_current_session(servers, name, session) {
                    persist_status_update(store, name, |status| status.resources = resources);
                }
            }
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    server = %name,
                    "failed to refresh MCP resources after list_changed notification"
                );
            }
        },
        ServerNotificationEvent::PromptsListChanged => match session.list_prompts().await {
            Ok(prompts) => {
                if is_current_session(servers, name, session) {
                    persist_status_update(store, name, |status| status.prompts = prompts);
                }
            }
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    server = %name,
                    "failed to refresh MCP prompts after list_changed notification"
                );
            }
        },
        ServerNotificationEvent::ResourceUpdated { uri } => {
            tracing::debug!(server = %name, uri = %uri, "MCP resource updated");
        }
        ServerNotificationEvent::Progress {
            token,
            progress,
            total,
            message,
        } => {
            tracing::debug!(
                server = %name,
                token = %token,
                progress,
                ?total,
                ?message,
                "MCP progress notification"
            );
        }
        ServerNotificationEvent::LogMessage { level, logger, .. } => {
            // Do not log untrusted `data` verbatim at info/warn in case a server
            // echoes user inputs; record level and logger metadata only.
            tracing::debug!(
                server = %name,
                level = %level,
                ?logger,
                "MCP server log notification"
            );
        }
        ServerNotificationEvent::Cancelled { request_id, reason } => {
            tracing::debug!(
                server = %name,
                ?request_id,
                ?reason,
                "MCP server cancellation notification"
            );
        }
    }
}

async fn refresh_tools_status(
    store: &Arc<Mutex<Store>>,
    servers: &Weak<McpServers>,
    name: &str,
    session: &Arc<Session>,
) {
    match session.refresh_tools().await {
        Ok(tools) => {
            if is_current_session(servers, name, session) {
                persist_status_update(store, name, |status| status.tools = tools);
            }
        }
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                server = %name,
                "failed to refresh MCP tools after list_changed notification"
            );
        }
    }
}

fn persist_status_update(
    store: &Arc<Mutex<Store>>,
    name: &str,
    update: impl FnOnce(&mut a206_core::McpServerStatus),
) {
    let result: Result<()> = store
        .lock()
        .map_err(poisoned("state"))
        .and_then(|mut guard| update_status(&mut guard, name, update));
    if let Err(error) = result
        && !matches!(error, GatewayError::NotFound(_))
    {
        crate::error::handle("mcp_notification_status", &error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Capability, Command, ErrorKind, Mode, Reply, ToolPolicy};
    use a206_protocol::Request;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    async fn send(g: &Gateway, body: Command) -> Reply {
        g.request(Request {
            id: Id::new_v4(),
            body,
        })
        .await
        .body
    }

    async fn mock_full_session() -> (
        Session,
        tokio::sync::mpsc::UnboundedSender<Value>,
        Arc<AtomicBool>,
    ) {
        let (client, server) = tokio::io::duplex(1 << 16);
        let (push_tx, mut push_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let updated = Arc::new(AtomicBool::new(false));
        let updated_srv = updated.clone();
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server);
            let mut lines = tokio::io::BufReader::new(read).lines();
            loop {
                tokio::select! {
                    pushed = push_rx.recv() => {
                        let Some(msg) = pushed else { break };
                        if write.write_all(format!("{msg}\n").as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    line = lines.next_line() => {
                        let Ok(Some(line)) = line else { break };
                        let msg: Value = serde_json::from_str(&line).unwrap();
                        let Some(id) = msg.get("id").cloned() else {
                            continue;
                        };
                        let result = match msg["method"].as_str() {
                            Some("initialize") => json!({
                                "protocolVersion": msg["params"]["protocolVersion"],
                                "capabilities": {
                                    "tools": { "listChanged": true },
                                    "resources": { "listChanged": true },
                                    "prompts": { "listChanged": true }
                                },
                                "serverInfo": { "name": "full-mock", "version": "1" }
                            }),
                            Some("tools/list") => json!({
                                "tools": [
                                    { "name": "safe_echo", "inputSchema": { "type": "object" } },
                                    { "name": "risky_op", "inputSchema": { "type": "object" } }
                                ]
                            }),
                            Some("tools/call") => json!({
                                "content": [{ "type": "text", "text": "tool-ran" }]
                            }),
                            Some("resources/list") => {
                                if updated_srv.load(Ordering::SeqCst) {
                                    json!({
                                        "resources": [
                                            { "uri": "doc://a", "name": "a", "mimeType": "text/plain" },
                                            { "uri": "doc://b", "name": "b", "mimeType": "text/plain" }
                                        ]
                                    })
                                } else {
                                    json!({
                                        "resources": [
                                            { "uri": "doc://a", "name": "a", "mimeType": "text/plain" }
                                        ]
                                    })
                                }
                            }
                            Some("resources/templates/list") => json!({
                                "resourceTemplates": [
                                    { "uriTemplate": "doc://{id}", "name": "doc-tpl" }
                                ]
                            }),
                            Some("resources/read") => json!({
                                "contents": [{
                                    "uri": msg["params"]["uri"],
                                    "mimeType": "text/plain",
                                    "text": "resource-body"
                                }]
                            }),
                            Some("prompts/list") => json!({
                                "prompts": [
                                    { "name": "brief", "description": "Brief summary" }
                                ]
                            }),
                            Some("prompts/get") => json!({
                                "description": "Brief",
                                "messages": [{
                                    "role": "user",
                                    "content": { "type": "text", "text": "Be brief" }
                                }]
                            }),
                            _ => continue,
                        };
                        let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                        if write.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let (read, write) = tokio::io::split(client);
        let session = Session::start((read, write), None, a206_mcp::Limits::default())
            .await
            .unwrap();
        (session, push_tx, updated)
    }

    /// INT-033 & INT-035: Gateway exposes resource/prompt inspection summaries on
    /// McpServerStatus, updates them on list_changed notifications, gates sampling
    /// & elicitation by thread policy, and routes MCP App bridge tool calls strictly
    /// through gateway policy without self-approval.
    #[tokio::test]
    async fn gateway_mcp_primitives_notifications_and_app_bridge_enforce_policy() {
        let state = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let executable = install.path().join("server");
        std::fs::write(&executable, b"").unwrap();
        let g = Gateway::open(state.path()).unwrap();

        let mut server = McpServerConfig {
            name: "full".into(),
            enabled: true,
            executable: executable.to_str().unwrap().into(),
            runtime_root: install.path().to_str().unwrap().into(),
            http: None,
            args: vec![],
            env: Default::default(),
            capabilities: [Capability::Network].into(),
            project: None,
            default_policy: ToolPolicy::Ask,
            tools: [("safe_echo".into(), ToolPolicy::Allow)].into(),
            timeout_seconds: None,
            program_directories: false,
        };
        server.tools.insert("risky_op".into(), ToolPolicy::Ask);

        let mut settings = g.snapshot().unwrap().settings;
        settings.mcp_servers = vec![server];
        assert_eq!(
            send(&g, Command::SaveSettings(Box::new(settings))).await,
            Reply::Ok
        );

        let Reply::Thread(thread) = send(
            &g,
            Command::CreateThread {
                title: "MCP Test".into(),
                mode: Mode::Research,
            },
        )
        .await
        else {
            panic!("thread created");
        };
        let permitted_model = ModelKey {
            provider: Id::new_v4(),
            model: format!("m-{}", Id::new_v4().simple()),
        };
        {
            let mut store = g.lock().unwrap();
            let t = store.thread_mut(thread.id).unwrap();
            t.grant.capabilities = [Capability::Network].into();
            t.model = Some(permitted_model.clone());
        }

        let (session, push_tx, updated) = mock_full_session().await;
        g.attach_mcp_session("full", session).unwrap();

        // Status immediately exposes bounded read-only resources and prompts summaries (INT-033).
        let status = &g.snapshot().unwrap().mcp_servers[0];
        assert_eq!(status.resources.len(), 1);
        assert_eq!(status.resources[0].uri, "doc://a");
        assert_eq!(status.prompts.len(), 1);
        assert_eq!(status.prompts[0].name, "brief");

        // Gateway resource/prompt primitives succeed under the thread's Network grant.
        let templates = g
            .list_mcp_resource_templates(thread.id, "full")
            .await
            .unwrap();
        assert_eq!(templates[0].uri_template, "doc://{id}");
        let read = g
            .read_mcp_resource(thread.id, "full", "doc://a")
            .await
            .unwrap();
        assert_eq!(read.contents.len(), 1);
        let prompt = g
            .get_mcp_prompt(thread.id, "full", "brief", None)
            .await
            .unwrap();
        assert_eq!(prompt.messages.len(), 1);

        // Server pushes notifications/resources/list_changed -> McpServerStatus refreshes.
        updated.store(true, Ordering::SeqCst);
        push_tx
            .send(json!({
                "jsonrpc": "2.0",
                "method": "notifications/resources/list_changed"
            }))
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if g.snapshot().unwrap().mcp_servers[0].resources.len() == 2 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "McpServerStatus.resources did not refresh after notification"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        // Sampling & elicitation policy gating (INT-033).
        let sampling_req = SamplingRequest {
            messages: vec![a206_mcp::SamplingMessage {
                role: a206_mcp::MessageRole::User,
                content: a206_mcp::Content::Text("hello".into()),
            }],
            model_preferences: None,
            system_prompt: None,
            max_tokens: 64,
            temperature: None,
            stop_sequences: vec![],
        };
        let mut sampling_policy = SamplingPolicy {
            allow_server_sampling: true,
            requires_user_approval: true,
            max_tokens_ceiling: 256,
            ..Default::default()
        };
        sampling_policy
            .allowed_models
            .insert(permitted_model.clone());
        assert!(matches!(
            g.authorize_mcp_sampling(
                thread.id,
                "full",
                &sampling_req,
                &sampling_policy,
                Some(&permitted_model),
                Approval::NotRequested
            ),
            Err(GatewayError::Mcp(McpError::ApprovalRequired))
        ));
        let grant = g
            .authorize_mcp_sampling(
                thread.id,
                "full",
                &sampling_req,
                &sampling_policy,
                Some(&permitted_model),
                Approval::Approved,
            )
            .unwrap();
        assert_eq!(grant.model, permitted_model);

        let elicit_req = ElicitationRequest::Form {
            message: "Confirm?".into(),
            schema: json!({ "type": "object" }),
        };
        assert!(matches!(
            g.validate_mcp_elicitation(thread.id, "full", &elicit_req, ElicitationActor::Agent),
            Err(GatewayError::Mcp(McpError::ElicitationAgentForbidden))
        ));
        g.validate_mcp_elicitation(thread.id, "full", &elicit_req, ElicitationActor::User)
            .unwrap();

        // SEP-1865 MCP App postMessage bridge dispatch (INT-035):
        // - `ui/initialize` returns non-privileged host capabilities.
        let init = g
            .dispatch_mcp_app_bridge(
                thread.id,
                "full",
                r#"{"jsonrpc":"2.0","id":1,"method":"ui/initialize","params":{"protocolVersion":"2026-01-26"}}"#,
                McpAppHostPolicy::default(),
            )
            .await
            .unwrap();
        assert!(matches!(init, McpAppBridgeOutcome::InitializeReply(_)));

        // - `tools/call` on an Allow tool succeeds through gateway policy.
        let allowed = g
            .dispatch_mcp_app_bridge(
                thread.id,
                "full",
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"safe_echo","arguments":{}}}"#,
                McpAppHostPolicy::default(),
            )
            .await
            .unwrap();
        assert!(matches!(allowed, McpAppBridgeOutcome::ToolResult { .. }));

        // - `tools/call` on an Ask tool is refused with ApprovalRequired (app cannot self-approve).
        let ask_err = g
            .dispatch_mcp_app_bridge(
                thread.id,
                "full",
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"risky_op","arguments":{}}}"#,
                McpAppHostPolicy::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            ask_err,
            GatewayError::Mcp(McpError::ApprovalRequired)
        ));

        // - Privilege escalation over the bridge is classified PermissionDenied.
        let priv_err = g
            .dispatch_mcp_app_bridge(
                thread.id,
                "full",
                r#"{"jsonrpc":"2.0","id":4,"method":"vault/readSecret","params":{"name":"k"}}"#,
                McpAppHostPolicy::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            crate::error::report(&priv_err).kind,
            ErrorKind::PermissionDenied
        );
    }
}
