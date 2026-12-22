use a206_antigravity_compat::{
    ANTIGRAVITY_CSRF_HEADER, CODEIUM_CSRF_HEADER, CatalogModel, CompatBackend, CompatConfig,
    ConnectCode, ConnectError, CreateConversationParams, DEFAULT_MAX_FRAME_LEN, ERROR_DETAIL_TYPE,
    EndStreamEnvelope, EnvelopeDecoder, EnvelopeError, ExposureMode, FLAG_COMPRESSED, FLAG_DATA,
    FLAG_END_STREAM, HealthStatus, ListConversationsParams, ListConversationsResult,
    LogChunkStream, RemoteConfig, SecretToken, SecurityConfigError, UpdateConversationParams,
    build_router, encode_data_json, encode_frame,
    proto::{
        ConversationMetadata, ConversationRunState, ConversationState, CreateConversationResponse,
        DeleteConversationResponse, GetAllPluginsResponse, GetSidecarEventsResponse,
        GetSidecarLogsRequest, GetSidecarsResponse, HealthResponse, ListConversationsResponse,
        ListSidecarLogFilesResponse, McpServerConnectionStatus, McpServerDescriptor,
        PluginDescriptor, PluginKind, PluginSource, RefreshMcpServersResponse, SidecarDescriptor,
        SidecarEvent, SidecarKind, SidecarLogChunk, SidecarLogFile, SidecarStatus,
    },
    resolve_model_alias,
};
use a206_core::{ErrorKind, ErrorReport, ModelKey};
use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tower::ServiceExt;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Deterministic in-memory mock backend (runtime-generated model IDs only)
// ---------------------------------------------------------------------------

struct MockBackend {
    sealed: AtomicBool,
    gateway_ready: AtomicBool,
    version: String,
    now_ms: AtomicU64,
    valid_remote_sessions: Mutex<HashSet<String>>,
    models: Mutex<Vec<CatalogModel>>,
    conversations: Mutex<BTreeMap<String, ConversationMetadata>>,
    created_models: Mutex<BTreeMap<String, Option<ModelKey>>>,
    plugins: Mutex<Vec<PluginDescriptor>>,
    mcp_servers: Mutex<Vec<McpServerDescriptor>>,
    sidecars: Mutex<Vec<SidecarDescriptor>>,
    sidecar_events: Mutex<BTreeMap<String, Vec<SidecarEvent>>>,
    sidecar_log_files: Mutex<BTreeMap<String, Vec<SidecarLogFile>>>,
    sidecar_log_streams: Mutex<BTreeMap<String, Vec<Result<SidecarLogChunk, ErrorReport>>>>,
}

impl MockBackend {
    fn new() -> Self {
        Self {
            sealed: AtomicBool::new(false),
            gateway_ready: AtomicBool::new(true),
            version: format!("0.1.0-test+{}", Uuid::new_v4().simple()),
            now_ms: AtomicU64::new(1_700_000_000_000),
            valid_remote_sessions: Mutex::new(HashSet::new()),
            models: Mutex::new(Vec::new()),
            conversations: Mutex::new(BTreeMap::new()),
            created_models: Mutex::new(BTreeMap::new()),
            plugins: Mutex::new(Vec::new()),
            mcp_servers: Mutex::new(Vec::new()),
            sidecars: Mutex::new(Vec::new()),
            sidecar_events: Mutex::new(BTreeMap::new()),
            sidecar_log_files: Mutex::new(BTreeMap::new()),
            sidecar_log_streams: Mutex::new(BTreeMap::new()),
        }
    }

    fn next_timestamp(&self) -> u64 {
        self.now_ms.fetch_add(1_000, Ordering::SeqCst)
    }

    fn add_runtime_model(&self, alias: String, display_name: String) -> CatalogModel {
        let model = CatalogModel {
            key: ModelKey {
                provider: Uuid::new_v4(),
                model: format!("mdl-{}", Uuid::new_v4().simple()),
            },
            display_name,
            aliases: vec![alias],
        };
        self.models.lock().unwrap().push(model.clone());
        model
    }
}

#[async_trait]
impl CompatBackend for MockBackend {
    async fn is_sealed_environment(&self) -> bool {
        self.sealed.load(Ordering::SeqCst)
    }

    async fn health(&self) -> Result<HealthStatus, ErrorReport> {
        Ok(HealthStatus {
            version: self.version.clone(),
            gateway_ready: self.gateway_ready.load(Ordering::SeqCst),
        })
    }

    async fn verify_remote_session(&self, bearer_token: &str) -> Result<bool, ErrorReport> {
        Ok(self
            .valid_remote_sessions
            .lock()
            .unwrap()
            .contains(bearer_token))
    }

    async fn list_models(&self) -> Result<Vec<CatalogModel>, ErrorReport> {
        Ok(self.models.lock().unwrap().clone())
    }

    async fn create_conversation(
        &self,
        params: CreateConversationParams,
    ) -> Result<ConversationMetadata, ErrorReport> {
        let id = Uuid::new_v4().to_string();
        let ts = self.next_timestamp();
        let run_state = if params.prompt.is_some() {
            ConversationRunState::RunStateRunning
        } else {
            ConversationRunState::RunStateIdle
        };
        let meta = ConversationMetadata {
            id: id.clone(),
            title: params.title.unwrap_or_else(|| "Untitled".to_owned()),
            state: ConversationState::Active,
            archived: false,
            starred: false,
            tags: params.tags,
            group_id: params.group_id,
            workspace_uris: params.workspace_uris,
            created_at_ms: ts,
            updated_at_ms: ts,
            run_state,
        };
        self.conversations
            .lock()
            .unwrap()
            .insert(id.clone(), meta.clone());
        self.created_models.lock().unwrap().insert(id, params.model);
        Ok(meta)
    }

    async fn list_conversations(
        &self,
        params: ListConversationsParams,
    ) -> Result<ListConversationsResult, ErrorReport> {
        let mut items: Vec<ConversationMetadata> = self
            .conversations
            .lock()
            .unwrap()
            .values()
            .filter(|c| params.include_archived || !c.archived)
            .filter(|c| !params.starred_only || c.starred)
            .filter(|c| {
                params
                    .tag
                    .as_ref()
                    .is_none_or(|tag| c.tags.iter().any(|t| t == tag))
            })
            .filter(|c| {
                params
                    .group_id
                    .as_ref()
                    .is_none_or(|g| c.group_id.as_ref() == Some(g))
            })
            .cloned()
            .collect();

        // Deterministic ordering: most recently updated first, then id.
        items.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });

        let total_size = items.len();
        let offset = match params.page_token.as_deref() {
            None => 0usize,
            Some(tok) => tok.parse::<usize>().map_err(|_| {
                ErrorReport::new(ErrorKind::InvalidRequest, "invalid pagination token")
            })?,
        };
        let page_size = params.page_size as usize;
        let slice: Vec<ConversationMetadata> =
            items.into_iter().skip(offset).take(page_size).collect();
        let next_offset = offset + slice.len();
        let next_page_token = (next_offset < total_size).then(|| next_offset.to_string());

        Ok(ListConversationsResult {
            conversations: slice,
            next_page_token,
            total_size,
        })
    }

    async fn get_conversation(
        &self,
        conversation_id: &str,
    ) -> Result<ConversationMetadata, ErrorReport> {
        self.conversations
            .lock()
            .unwrap()
            .get(conversation_id)
            .cloned()
            .ok_or_else(|| {
                ErrorReport::new(
                    ErrorKind::NotFound,
                    format!("conversation {conversation_id} not found"),
                )
            })
    }

    async fn update_conversation(
        &self,
        params: UpdateConversationParams,
    ) -> Result<ConversationMetadata, ErrorReport> {
        let mut map = self.conversations.lock().unwrap();
        let entry = map.get_mut(&params.conversation_id).ok_or_else(|| {
            ErrorReport::new(
                ErrorKind::NotFound,
                format!("conversation {} not found", params.conversation_id),
            )
        })?;
        if let Some(title) = params.patch.title {
            entry.title = title;
        }
        if let Some(archived) = params.patch.archived {
            entry.archived = archived;
            entry.state = if archived {
                ConversationState::Archived
            } else {
                ConversationState::Active
            };
        }
        if let Some(starred) = params.patch.starred {
            entry.starred = starred;
        }
        if let Some(tags) = params.patch.tags {
            entry.tags = tags;
        }
        if let Some(group_id) = params.patch.group_id {
            entry.group_id = group_id;
        }
        entry.updated_at_ms = self.next_timestamp();
        Ok(entry.clone())
    }

    async fn delete_conversation(&self, conversation_id: &str) -> Result<(), ErrorReport> {
        let removed = self.conversations.lock().unwrap().remove(conversation_id);
        if removed.is_none() {
            return Err(ErrorReport::new(
                ErrorKind::NotFound,
                format!("conversation {conversation_id} not found"),
            ));
        }
        Ok(())
    }

    async fn get_all_plugins(
        &self,
        workspace_uris: &[String],
    ) -> Result<Vec<PluginDescriptor>, ErrorReport> {
        let mut list = self.plugins.lock().unwrap().clone();
        if !workspace_uris.is_empty() {
            list.push(PluginDescriptor {
                id: "skill.workspace-local".to_owned(),
                name: "workspace-local".to_owned(),
                version: None,
                kind: PluginKind::Skill,
                source: PluginSource::Project,
                enabled: true,
                description: Some(format!("scoped to {}", workspace_uris[0])),
                capabilities: vec![],
            });
        }
        Ok(list)
    }

    async fn refresh_mcp_servers(
        &self,
        server_name: Option<&str>,
    ) -> Result<Vec<McpServerDescriptor>, ErrorReport> {
        let servers = self.mcp_servers.lock().unwrap();
        match server_name {
            None => Ok(servers.clone()),
            Some(target) => {
                let filtered: Vec<_> = servers
                    .iter()
                    .filter(|s| s.name == target)
                    .cloned()
                    .collect();
                if filtered.is_empty() {
                    Err(ErrorReport::new(
                        ErrorKind::NotFound,
                        format!("mcp server {target} not found"),
                    ))
                } else {
                    Ok(filtered)
                }
            }
        }
    }

    async fn get_sidecars(&self) -> Result<Vec<SidecarDescriptor>, ErrorReport> {
        Ok(self.sidecars.lock().unwrap().clone())
    }

    async fn get_sidecar_events(
        &self,
        sidecar_id: &str,
        since_cursor: Option<u64>,
        limit: u32,
    ) -> Result<GetSidecarEventsResponse, ErrorReport> {
        let map = self.sidecar_events.lock().unwrap();
        let events = map.get(sidecar_id).ok_or_else(|| {
            ErrorReport::new(
                ErrorKind::NotFound,
                format!("sidecar {sidecar_id} not found"),
            )
        })?;
        let filtered: Vec<SidecarEvent> = events
            .iter()
            .filter(|ev| since_cursor.is_none_or(|c| ev.cursor > c))
            .take(limit as usize)
            .cloned()
            .collect();
        let next_cursor = filtered.last().map(|ev| ev.cursor);
        Ok(GetSidecarEventsResponse {
            events: filtered,
            next_cursor,
        })
    }

    async fn list_sidecar_log_files(
        &self,
        sidecar_id: &str,
    ) -> Result<Vec<SidecarLogFile>, ErrorReport> {
        self.sidecar_log_files
            .lock()
            .unwrap()
            .get(sidecar_id)
            .cloned()
            .ok_or_else(|| {
                ErrorReport::new(
                    ErrorKind::NotFound,
                    format!("sidecar {sidecar_id} not found"),
                )
            })
    }

    async fn stream_sidecar_logs(
        &self,
        params: GetSidecarLogsRequest,
    ) -> Result<LogChunkStream, ErrorReport> {
        let items = self
            .sidecar_log_streams
            .lock()
            .unwrap()
            .get(&params.sidecar_id)
            .cloned()
            .ok_or_else(|| {
                ErrorReport::new(
                    ErrorKind::NotFound,
                    format!("sidecar {} not found", params.sidecar_id),
                )
            })?;
        let limited = match params.tail_lines {
            Some(tail) if (tail as usize) < items.len() => {
                items[items.len() - tail as usize..].to_vec()
            }
            _ => items,
        };
        Ok(Box::pin(futures_util::stream::iter(limited)))
    }
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

struct TestHarness {
    router: Router,
    backend: Arc<MockBackend>,
    host: String,
    csrf_token: String,
}

impl TestHarness {
    fn loopback() -> Self {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5387);
        let csrf_token = Uuid::new_v4().simple().to_string();
        let config = CompatConfig::loopback(addr, csrf_token.clone()).unwrap();
        let backend = Arc::new(MockBackend::new());
        let router = build_router(config, backend.clone()).unwrap();
        Self {
            router,
            backend,
            host: "127.0.0.1:5387".to_owned(),
            csrf_token,
        }
    }

    fn loopback_with_max_frame(max_frame: usize) -> Self {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5387);
        let csrf_token = Uuid::new_v4().simple().to_string();
        let config = CompatConfig::loopback(addr, csrf_token.clone())
            .unwrap()
            .with_max_frame_bytes(max_frame)
            .unwrap()
            .with_max_body_bytes(max_frame.max(4096))
            .unwrap();
        let backend = Arc::new(MockBackend::new());
        let router = build_router(config, backend.clone()).unwrap();
        Self {
            router,
            backend,
            host: "127.0.0.1:5387".to_owned(),
            csrf_token,
        }
    }

    async fn post_json(&self, path: &str, payload: &Value) -> (StatusCode, Vec<u8>) {
        let req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::HOST, &self.host)
            .header(header::CONTENT_TYPE, "application/json")
            .header(CODEIUM_CSRF_HEADER, &self.csrf_token)
            .body(Body::from(serde_json::to_vec(payload).unwrap()))
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (status, bytes)
    }

    async fn post_json_ok<T: DeserializeOwned>(&self, path: &str, payload: &Value) -> T {
        let (status, bytes) = self.post_json(path, payload).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "unexpected status for {path}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn get(&self, path: &str) -> (StatusCode, Vec<u8>) {
        let req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::HOST, &self.host)
            .header(CODEIUM_CSRF_HEADER, &self.csrf_token)
            .body(Body::empty())
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (status, bytes)
    }
}

// ---------------------------------------------------------------------------
// 1. ConversationService unary endpoints + update_mask + pagination
// ---------------------------------------------------------------------------

#[tokio::test]
async fn conversation_service_crud_update_mask_and_pagination() {
    let harness = TestHarness::loopback();
    let alias = format!("tier-{}", Uuid::new_v4().simple());
    let model = harness
        .backend
        .add_runtime_model(alias.clone(), format!("Model {}", Uuid::new_v4().simple()));

    // Create 3 conversations (one with model_alias & prompt items, two others).
    let created1: CreateConversationResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/CreateConversation",
            &json!({
                "title": "Alpha",
                "prompt": [{"text": "Investigate build failure"}],
                "workspace_uris": ["file:///workspace/alpha"],
                "model_alias": alias,
                "group_id": "grp-1",
                "tags": ["ops", "triage"]
            }),
        )
        .await;
    assert_eq!(created1.state, ConversationState::Active);
    assert_eq!(
        harness
            .backend
            .created_models
            .lock()
            .unwrap()
            .get(&created1.conversation_id)
            .cloned()
            .flatten(),
        Some(model.key.clone())
    );

    let created2: CreateConversationResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/CreateConversation",
            &json!({
                "title": "Beta",
                "prompt": "Check logs",
                "workspace_uris": ["file:///workspace/beta"],
                "group_id": "grp-1",
                "tags": ["ops"]
            }),
        )
        .await;

    let created3: CreateConversationResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/CreateConversation",
            &json!({
                "title": "Gamma",
                "group_id": "grp-2",
                "tags": ["docs"]
            }),
        )
        .await;

    // GetConversation returns full metadata.
    let meta1: ConversationMetadata = harness
        .post_json_ok(
            "/product.v1.ConversationService/GetConversation",
            &json!({ "conversation_id": created1.conversation_id }),
        )
        .await;
    assert_eq!(meta1.title, "Alpha");
    assert_eq!(meta1.group_id.as_deref(), Some("grp-1"));
    assert_eq!(meta1.workspace_uris, vec!["file:///workspace/alpha"]);
    assert_eq!(meta1.run_state, ConversationRunState::RunStateRunning);
    assert!(!meta1.archived);
    assert!(!meta1.starred);

    // UpdateConversation with explicit update_mask ONLY updates masked fields.
    let updated1: ConversationMetadata = harness
        .post_json_ok(
            "/product.v1.ConversationService/UpdateConversation",
            &json!({
                "conversation_id": created1.conversation_id,
                "title": "Should NOT apply",
                "starred": true,
                "archived": true,
                "update_mask": ["starred"]
            }),
        )
        .await;
    assert_eq!(updated1.title, "Alpha", "unmasked title must remain intact");
    assert!(updated1.starred, "masked starred must update");
    assert!(!updated1.archived, "unmasked archived must remain intact");

    // UpdateConversation with CSV update_mask archives created3 and clears group_id.
    let updated3: ConversationMetadata = harness
        .post_json_ok(
            "/product.v1.ConversationService/UpdateConversation",
            &json!({
                "conversation_id": created3.conversation_id,
                "archived": true,
                "update_mask": "archived,group_id"
            }),
        )
        .await;
    assert!(updated3.archived);
    assert_eq!(updated3.state, ConversationState::Archived);
    assert_eq!(updated3.group_id, None);

    // Unknown update_mask path is rejected with 400 invalid_argument.
    let (bad_status, bad_body) = harness
        .post_json(
            "/product.v1.ConversationService/UpdateConversation",
            &json!({
                "conversation_id": created1.conversation_id,
                "update_mask": ["nonexistent_field"]
            }),
        )
        .await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST);
    let err: ConnectError = serde_json::from_slice(&bad_body).unwrap();
    assert_eq!(err.code, ConnectCode::InvalidArgument);

    // Partial patch without update_mask updates supplied fields and preserves unset ones.
    let patched2: ConversationMetadata = harness
        .post_json_ok(
            "/product.v1.ConversationService/UpdateConversation",
            &json!({
                "conversationId": created2.conversation_id,
                "title": "Beta Renamed",
                "tags": ["ops", "urgent"]
            }),
        )
        .await;
    assert_eq!(patched2.title, "Beta Renamed");
    assert_eq!(patched2.group_id.as_deref(), Some("grp-1"));
    assert_eq!(patched2.tags, vec!["ops", "urgent"]);

    // ListConversations: default hides archived; pagination across page_size=1.
    let page1: ListConversationsResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/ListConversations",
            &json!({ "page_size": 1 }),
        )
        .await;
    assert_eq!(page1.total_size, 2);
    assert_eq!(page1.conversations.len(), 1);
    assert!(page1.next_page_token.is_some());

    let page2: ListConversationsResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/ListConversations",
            &json!({
                "page_size": 1,
                "page_token": page1.next_page_token
            }),
        )
        .await;
    assert_eq!(page2.total_size, 2);
    assert_eq!(page2.conversations.len(), 1);
    assert_eq!(page2.next_page_token, None);
    assert_ne!(page1.conversations[0].id, page2.conversations[0].id);

    // Filters: include_archived, starred_only, tag, group_id.
    let all: ListConversationsResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/ListConversations",
            &json!({ "include_archived": true }),
        )
        .await;
    assert_eq!(all.total_size, 3);

    let starred: ListConversationsResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/ListConversations",
            &json!({ "starred_only": true }),
        )
        .await;
    assert_eq!(starred.conversations.len(), 1);
    assert_eq!(starred.conversations[0].id, created1.conversation_id);

    let tagged: ListConversationsResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/ListConversations",
            &json!({ "tag": "urgent", "group_id": "grp-1" }),
        )
        .await;
    assert_eq!(tagged.conversations.len(), 1);
    assert_eq!(tagged.conversations[0].id, created2.conversation_id);

    // DeleteConversation returns {} and removes the conversation.
    let deleted: DeleteConversationResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/DeleteConversation",
            &json!({ "conversation_id": created2.conversation_id }),
        )
        .await;
    assert_eq!(deleted, DeleteConversationResponse {});

    let (missing_status, missing_body) = harness
        .post_json(
            "/product.v1.ConversationService/GetConversation",
            &json!({ "conversation_id": created2.conversation_id }),
        )
        .await;
    assert_eq!(missing_status, StatusCode::NOT_FOUND);
    let err: ConnectError = serde_json::from_slice(&missing_body).unwrap();
    assert_eq!(err.code, ConnectCode::NotFound);
}

// ---------------------------------------------------------------------------
// 2. LanguageServerService read-only endpoints + /healthz
// ---------------------------------------------------------------------------

#[tokio::test]
async fn language_server_read_only_endpoints_and_healthz() {
    let harness = TestHarness::loopback();

    harness.backend.plugins.lock().unwrap().extend([
        PluginDescriptor {
            id: "agent206.git".to_owned(),
            name: "git".to_owned(),
            version: Some("0.1.0".to_owned()),
            kind: PluginKind::Extension,
            source: PluginSource::Bundled,
            enabled: true,
            description: Some("Local git inspection".to_owned()),
            capabilities: vec!["git_read".to_owned()],
        },
        PluginDescriptor {
            id: "mcp.docs".to_owned(),
            name: "docs".to_owned(),
            version: None,
            kind: PluginKind::McpServer,
            source: PluginSource::Configured,
            enabled: true,
            description: None,
            capabilities: vec![],
        },
    ]);

    harness
        .backend
        .mcp_servers
        .lock()
        .unwrap()
        .push(McpServerDescriptor {
            name: "docs".to_owned(),
            enabled: true,
            status: McpServerConnectionStatus::Connected,
            tool_count: 2,
            tools: vec!["search".to_owned(), "fetch".to_owned()],
            last_error: None,
        });

    let sidecar_id = format!("joshua-{}", Uuid::new_v4().simple());
    harness
        .backend
        .sidecars
        .lock()
        .unwrap()
        .push(SidecarDescriptor {
            sidecar_id: sidecar_id.clone(),
            name: "embedded-joshua".to_owned(),
            kind: SidecarKind::Joshua,
            enabled: true,
            status: SidecarStatus::Running,
            start_time_ms: Some(1_700_000_000_123),
            last_error: None,
            plugin_path: None,
        });

    harness.backend.sidecar_events.lock().unwrap().insert(
        sidecar_id.clone(),
        vec![
            SidecarEvent {
                cursor: 1,
                timestamp_ms: 1_700_000_000_200,
                level: "info".to_owned(),
                event_type: "started".to_owned(),
                message: "sidecar started".to_owned(),
            },
            SidecarEvent {
                cursor: 2,
                timestamp_ms: 1_700_000_000_300,
                level: "info".to_owned(),
                event_type: "ready".to_owned(),
                message: "sidecar ready".to_owned(),
            },
        ],
    );

    harness.backend.sidecar_log_files.lock().unwrap().insert(
        sidecar_id.clone(),
        vec![SidecarLogFile {
            name: "stdout.log".to_owned(),
            size_bytes: 2048,
            modified_at_ms: Some(1_700_000_000_400),
        }],
    );

    // GET /healthz does not leak vault or secret internals.
    let (status, bytes) = harness.get("/healthz").await;
    assert_eq!(status, StatusCode::OK);
    let health_json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(health_json.as_object().unwrap().len(), 3);
    let health: HealthResponse = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(health.status, "ok");
    assert!(health.gateway_ready);
    assert_eq!(health.version, harness.backend.version);

    // GetAllPlugins
    let plugins: GetAllPluginsResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/GetAllPlugins",
            &json!({ "workspace_uris": ["file:///repo/demo"] }),
        )
        .await;
    assert_eq!(plugins.plugins.len(), 3);

    // RefreshMcpServers
    let refreshed: RefreshMcpServersResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/RefreshMcpServers",
            &json!({ "server_name": "docs" }),
        )
        .await;
    assert_eq!(refreshed.servers.len(), 1);
    assert_eq!(refreshed.servers[0].tool_count, 2);

    // GetSidecars
    let sidecars: GetSidecarsResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/GetSidecars",
            &json!({}),
        )
        .await;
    assert_eq!(sidecars.sidecars.len(), 1);
    assert_eq!(sidecars.sidecars[0].sidecar_id, sidecar_id);

    // GetSidecarEvents with since_cursor
    let events: GetSidecarEventsResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/GetSidecarEvents",
            &json!({ "sidecar_id": sidecar_id, "since_cursor": 1, "limit": 10 }),
        )
        .await;
    assert_eq!(events.events.len(), 1);
    assert_eq!(events.events[0].cursor, 2);
    assert_eq!(events.next_cursor, Some(2));

    // ListSidecarLogFiles
    let files: ListSidecarLogFilesResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/ListSidecarLogFiles",
            &json!({ "sidecar_id": sidecar_id }),
        )
        .await;
    assert_eq!(files.files.len(), 1);
    assert_eq!(files.files[0].name, "stdout.log");

    // Restricted mutation RPCs are not exposed (501 unimplemented).
    for restricted in [
        "/exa.language_server_pb.LanguageServerService/JetboxWriteState",
        "/exa.language_server_pb.LanguageServerService/DeletePlugin",
        "/exa.language_server_pb.LanguageServerService/InstallCustomization",
        "/exa.language_server_pb.LanguageServerService/ManageSidecar",
    ] {
        let (status, body) = harness.post_json(restricted, &json!({})).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        let err: ConnectError = serde_json::from_slice(&body).unwrap();
        assert_eq!(err.code, ConnectCode::Unimplemented);
    }
}

// ---------------------------------------------------------------------------
// 3. 5-byte Connect envelope streaming GetSidecarLogs & codec unit tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_sidecar_logs_streams_connect_envelopes_and_trailers() {
    let harness = TestHarness::loopback();
    let sidecar_id = format!("worker-{}", Uuid::new_v4().simple());

    // Success stream: 2 data frames + 0x02 empty trailer.
    harness.backend.sidecar_log_streams.lock().unwrap().insert(
        sidecar_id.clone(),
        vec![
            Ok(SidecarLogChunk {
                sidecar_id: sidecar_id.clone(),
                seq: 1,
                timestamp_ms: 1_700_000_001_000,
                stream: "stdout".to_owned(),
                line: "booting worker".to_owned(),
            }),
            Ok(SidecarLogChunk {
                sidecar_id: sidecar_id.clone(),
                seq: 2,
                timestamp_ms: 1_700_000_002_000,
                stream: "stdout".to_owned(),
                line: "worker ready".to_owned(),
            }),
        ],
    );

    let req_bytes = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id: sidecar_id.clone(),
            file_name: None,
            tail_lines: None,
            follow: false,
        },
        DEFAULT_MAX_FRAME_LEN,
    )
    .unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::from(req_bytes))
        .unwrap();

    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/connect+json"
    );
    let raw = resp.into_body().collect().await.unwrap().to_bytes();

    let mut decoder = EnvelopeDecoder::default();
    let frames = decoder.feed(&raw).unwrap();
    decoder.finish().unwrap();
    assert_eq!(frames.len(), 3);
    assert!(frames[0].is_data());
    assert!(frames[1].is_data());
    assert!(frames[2].is_end_stream());

    let c1: SidecarLogChunk = frames[0].decode_json().unwrap();
    let c2: SidecarLogChunk = frames[1].decode_json().unwrap();
    let trailer: EndStreamEnvelope = frames[2].decode_json().unwrap();
    assert_eq!(c1.line, "booting worker");
    assert_eq!(c2.line, "worker ready");
    assert!(trailer.error.is_none());

    // Mid-stream error: 1 data frame + 0x02 error trailer carrying correlation ID and cause.
    let failing_id = format!("failing-{}", Uuid::new_v4().simple());
    let corr = Uuid::new_v4();
    let report = ErrorReport::new(ErrorKind::Unavailable, "log pipe closed")
        .caused_by(ErrorReport::new(ErrorKind::Storage, "backing file rotated"))
        .with_correlation(corr);
    harness.backend.sidecar_log_streams.lock().unwrap().insert(
        failing_id.clone(),
        vec![
            Ok(SidecarLogChunk {
                sidecar_id: failing_id.clone(),
                seq: 1,
                timestamp_ms: 1_700_000_003_000,
                stream: "stderr".to_owned(),
                line: "partial line".to_owned(),
            }),
            Err(report),
        ],
    );

    let fail_req_bytes = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id: failing_id,
            file_name: None,
            tail_lines: None,
            follow: false,
        },
        DEFAULT_MAX_FRAME_LEN,
    )
    .unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::from(fail_req_bytes))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.into_body().collect().await.unwrap().to_bytes();

    let mut decoder = EnvelopeDecoder::default();
    let frames = decoder.feed(&raw).unwrap();
    decoder.finish().unwrap();
    assert_eq!(frames.len(), 2);
    assert!(frames[0].is_data());
    assert!(frames[1].is_end_stream());
    let trailer: EndStreamEnvelope = frames[1].decode_json().unwrap();
    let err = trailer.error.expect("error trailer");
    assert_eq!(err.code, ConnectCode::Unavailable);
    assert_eq!(
        err.details[0].correlation_id.as_deref(),
        Some(corr.to_string().as_str())
    );
    assert_eq!(err.details[0].causes.len(), 1);
    assert_eq!(err.details[0].causes[0].message, "backing file rotated");
}

#[tokio::test]
async fn get_sidecar_logs_rejects_oversized_request_and_response_frames() {
    let harness = TestHarness::loopback_with_max_frame(256);

    // Oversized request frame header (> 256 bytes) is rejected cleanly.
    let mut oversized_req = Vec::new();
    oversized_req.push(FLAG_DATA);
    oversized_req.extend_from_slice(&(1024u32).to_be_bytes());
    oversized_req.extend_from_slice(&[b'a'; 64]);

    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::from(oversized_req))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let err: ConnectError = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ConnectCode::ResourceExhausted);

    // Oversized response chunk terminates stream with 0x02 resource_exhausted trailer.
    let big_id = format!("big-{}", Uuid::new_v4().simple());
    harness.backend.sidecar_log_streams.lock().unwrap().insert(
        big_id.clone(),
        vec![Ok(SidecarLogChunk {
            sidecar_id: big_id.clone(),
            seq: 1,
            timestamp_ms: 1_700_000_004_000,
            stream: "stdout".to_owned(),
            line: "x".repeat(512),
        })],
    );

    let req_bytes = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id: big_id,
            file_name: None,
            tail_lines: None,
            follow: false,
        },
        256,
    )
    .unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::from(req_bytes))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    let mut decoder = EnvelopeDecoder::new(256);
    let frames = decoder.feed(&raw).unwrap();
    decoder.finish().unwrap();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_end_stream());
    let trailer: EndStreamEnvelope = frames[0].decode_json().unwrap();
    assert_eq!(trailer.error.unwrap().code, ConnectCode::ResourceExhausted);
}

#[test]
fn envelope_codec_handles_fragmentation_and_rejects_bad_flags_and_oversize() {
    let f1 = encode_frame(FLAG_DATA, br#"{"a":1}"#, 128).unwrap();
    let f2 = encode_frame(FLAG_END_STREAM, b"{}", 128).unwrap();
    let mut wire = Vec::new();
    wire.extend_from_slice(&f1);
    wire.extend_from_slice(&f2);

    // Feed 1 byte at a time to test incremental framing.
    let mut decoder = EnvelopeDecoder::new(128);
    let mut decoded = Vec::new();
    for byte in &wire {
        decoded.extend(decoder.feed(&[*byte]).unwrap());
    }
    decoder.finish().unwrap();
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].flags, FLAG_DATA);
    assert_eq!(decoded[0].payload, br#"{"a":1}"#);
    assert_eq!(decoded[1].flags, FLAG_END_STREAM);
    assert_eq!(decoded[1].payload, b"{}");

    // Compression flag 0x01 rejected.
    let mut dec = EnvelopeDecoder::new(128);
    let err = dec
        .feed(&[FLAG_COMPRESSED, 0, 0, 0, 2, b'{', b'}'])
        .unwrap_err();
    assert!(matches!(
        err,
        EnvelopeError::UnsupportedCompression { flags: 0x01 }
    ));

    // Unknown flag 0x04 rejected.
    let mut dec = EnvelopeDecoder::new(128);
    let err = dec.feed(&[0x04, 0, 0, 0, 2, b'{', b'}']).unwrap_err();
    assert!(matches!(
        err,
        EnvelopeError::UnsupportedFlags { flags: 0x04 }
    ));

    // Oversized header rejected immediately before payload arrives.
    let mut dec = EnvelopeDecoder::new(16);
    let err = dec.feed(&[FLAG_DATA, 0, 0, 0, 17]).unwrap_err();
    assert!(matches!(
        err,
        EnvelopeError::FrameTooLarge {
            length: 17,
            max_len: 16
        }
    ));

    // Truncated trailing bytes rejected on finish().
    let mut dec = EnvelopeDecoder::new(128);
    assert!(dec.feed(&[FLAG_DATA, 0, 0, 0, 4, b'{']).unwrap().is_empty());
    assert!(matches!(
        dec.finish(),
        Err(EnvelopeError::TruncatedFrame { remaining: 6 })
    ));

    // Zero-length frame decodes cleanly.
    let mut dec = EnvelopeDecoder::new(128);
    let zero_frames = dec.feed(&[FLAG_DATA, 0, 0, 0, 0]).unwrap();
    dec.finish().unwrap();
    assert_eq!(zero_frames.len(), 1);
    assert!(zero_frames[0].payload.is_empty());
}

#[tokio::test]
async fn streaming_immediate_error_and_edge_case_validations() {
    let harness = TestHarness::loopback();

    // Missing sidecar on GetSidecarLogs returns 200 OK + 0x02 not_found trailer.
    let missing_id = format!("missing-{}", Uuid::new_v4().simple());
    let req_bytes = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id: missing_id,
            file_name: None,
            tail_lines: None,
            follow: false,
        },
        DEFAULT_MAX_FRAME_LEN,
    )
    .unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::from(req_bytes))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    let mut dec = EnvelopeDecoder::default();
    let frames = dec.feed(&raw).unwrap();
    dec.finish().unwrap();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_end_stream());
    let trailer: EndStreamEnvelope = frames[0].decode_json().unwrap();
    assert_eq!(trailer.error.unwrap().code, ConnectCode::NotFound);

    // Wrong Content-Type (application/json) on streaming endpoint -> 415.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::from("{}"))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // Mismatched auth headers (valid CSRF + wrong Bearer) -> 401.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, &harness.host)
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", Uuid::new_v4().simple()),
        )
        .body(Body::empty())
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Negative page_size rejected with 400 invalid_argument.
    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/ListConversations",
            &json!({ "page_size": -5 }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err: ConnectError = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ConnectCode::InvalidArgument);

    // Object form update_mask {"paths": [...]} and empty update_mask rejection.
    let created: CreateConversationResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/CreateConversation",
            &json!({ "title": "MaskTest" }),
        )
        .await;
    let updated: ConversationMetadata = harness
        .post_json_ok(
            "/product.v1.ConversationService/UpdateConversation",
            &json!({
                "conversation_id": created.conversation_id,
                "title": "MaskedTitle",
                "starred": true,
                "update_mask": { "paths": ["title"] }
            }),
        )
        .await;
    assert_eq!(updated.title, "MaskedTitle");
    assert!(!updated.starred);

    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/UpdateConversation",
            &json!({
                "conversation_id": created.conversation_id,
                "update_mask": []
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err: ConnectError = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ConnectCode::InvalidArgument);
}

// ---------------------------------------------------------------------------
// 4. Security & policy enforcement tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_guards_reject_bad_host_origin_auth_content_type_and_sealed_env() {
    let harness = TestHarness::loopback();

    // Bad Host -> 421 Misdirected Request.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, "evil.rebound.test:5387")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::empty())
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::MISDIRECTED_REQUEST);

    // Cross-origin Origin -> 403 Forbidden.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, &harness.host)
        .header(header::ORIGIN, "https://attacker.example")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::empty())
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Same-origin Origin succeeds.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, &harness.host)
        .header(header::ORIGIN, format!("http://{}", harness.host))
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::empty())
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Missing token -> 401 Unauthorized.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, &harness.host)
        .body(Body::empty())
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Wrong CSRF token -> 401 Unauthorized.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, &harness.host)
        .header(CODEIUM_CSRF_HEADER, Uuid::new_v4().simple().to_string())
        .body(Body::empty())
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Valid Bearer and valid x-antigravity-csrf-token both succeed on loopback.
    for (hdr, val) in [
        (
            header::AUTHORIZATION,
            format!("Bearer {}", harness.csrf_token),
        ),
        (ANTIGRAVITY_CSRF_HEADER, harness.csrf_token.clone()),
    ] {
        let req = Request::builder()
            .method(Method::GET)
            .uri("/healthz")
            .header(header::HOST, &harness.host)
            .header(hdr, val)
            .body(Body::empty())
            .unwrap();
        let resp = harness.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Wrong Content-Type on POST -> 415 Unsupported Media Type.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/ListConversations")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "text/plain")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::from("{}"))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // Sealed environment refusal (ENV-007) -> 412 failed_precondition on EVERY endpoint.
    harness.backend.sealed.store(true, Ordering::SeqCst);
    let (status, body) = harness.get("/healthz").await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    let err: ConnectError = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ConnectCode::FailedPrecondition);

    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/ListConversations",
            &json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    let err: ConnectError = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ConnectCode::FailedPrecondition);
}

#[tokio::test]
async fn non_loopback_plain_http_refused_and_remote_https_requires_broker_session() {
    let remote_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), 8443);

    // Startup refusal: non-loopback plain HTTP.
    let err =
        CompatConfig::remote(remote_addr, false, vec!["gw.test:8443".into()], true).unwrap_err();
    assert_eq!(
        err,
        SecurityConfigError::NonLoopbackPlainHttp { addr: remote_addr }
    );

    // Startup refusal: remote without TOTP/broker session requirement.
    let err =
        CompatConfig::remote(remote_addr, true, vec!["gw.test:8443".into()], false).unwrap_err();
    assert_eq!(
        err,
        SecurityConfigError::RemoteSessionAuthRequired { addr: remote_addr }
    );

    // Startup refusal: non-loopback address in Loopback mode.
    let err = CompatConfig::loopback(remote_addr, Uuid::new_v4().simple().to_string()).unwrap_err();
    assert_eq!(
        err,
        SecurityConfigError::NonLoopbackAddress { addr: remote_addr }
    );

    // build_router also validates manually constructed invalid configs.
    let bad_manual = CompatConfig {
        exposure: ExposureMode::Remote(RemoteConfig {
            listen_addr: remote_addr,
            tls_enabled: false,
            allowed_hosts: vec!["gw.test:8443".into()],
            require_broker_session: true,
        }),
        max_body_bytes: DEFAULT_MAX_FRAME_LEN,
        max_frame_bytes: DEFAULT_MAX_FRAME_LEN,
    };
    assert!(matches!(
        build_router(bad_manual, Arc::new(MockBackend::new())),
        Err(SecurityConfigError::NonLoopbackPlainHttp { .. })
    ));

    // Valid remote HTTPS configuration enforces broker session + https:// Origin.
    let config =
        CompatConfig::remote(remote_addr, true, vec!["gw.test:8443".into()], true).unwrap();
    let backend = Arc::new(MockBackend::new());
    let session = Uuid::new_v4().simple().to_string();
    backend
        .valid_remote_sessions
        .lock()
        .unwrap()
        .insert(session.clone());
    let router = build_router(config, backend).unwrap();

    // Valid session + https:// Origin succeeds.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, "gw.test:8443")
        .header(header::ORIGIN, "https://gw.test:8443")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );

    // Plain http:// Origin rejected even with valid session.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, "gw.test:8443")
        .header(header::ORIGIN, "http://gw.test:8443")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // Static CSRF header without valid Bearer session is rejected in remote mode.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, "gw.test:8443")
        .header(CODEIUM_CSRF_HEADER, &session)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn unknown_or_ambiguous_model_alias_refused_against_live_catalog() {
    let harness = TestHarness::loopback();
    let shared_alias = format!("shared-{}", Uuid::new_v4().simple());
    let m1 = harness.backend.add_runtime_model(
        shared_alias.clone(),
        format!("Display {}", Uuid::new_v4().simple()),
    );
    let m2 = harness.backend.add_runtime_model(
        shared_alias.clone(),
        format!("Display {}", Uuid::new_v4().simple()),
    );

    // Unknown alias fails with 404 not_found (never falls back).
    let unknown = format!("unknown-{}", Uuid::new_v4().simple());
    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/CreateConversation",
            &json!({ "model_alias": unknown }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let err: ConnectError = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ConnectCode::NotFound);

    // Ambiguous alias fails with 400 invalid_argument.
    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/CreateConversation",
            &json!({ "model_alias": shared_alias }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err: ConnectError = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ConnectCode::InvalidArgument);

    // Exact provider/model resolves unambiguously.
    let catalog = harness.backend.models.lock().unwrap().clone();
    let qualified = format!("{}/{}", m1.key.provider, m1.key.model);
    assert_eq!(resolve_model_alias(&qualified, &catalog).unwrap(), m1.key);
    assert_eq!(
        resolve_model_alias(&m2.display_name.to_uppercase(), &catalog).unwrap(),
        m2.key
    );
}

// ---------------------------------------------------------------------------
// 5. ErrorKind -> ConnectCode mapping, correlation, causes & secret redaction
// ---------------------------------------------------------------------------

#[test]
fn error_kind_mapping_preserves_correlation_causes_and_redacts_secrets() {
    let cases = [
        (
            ErrorKind::InvalidRequest,
            ConnectCode::InvalidArgument,
            StatusCode::BAD_REQUEST,
        ),
        (
            ErrorKind::NotFound,
            ConnectCode::NotFound,
            StatusCode::NOT_FOUND,
        ),
        (
            ErrorKind::Conflict,
            ConnectCode::AlreadyExists,
            StatusCode::CONFLICT,
        ),
        (
            ErrorKind::PermissionDenied,
            ConnectCode::PermissionDenied,
            StatusCode::FORBIDDEN,
        ),
        (
            ErrorKind::Unavailable,
            ConnectCode::Unavailable,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            ErrorKind::Timeout,
            ConnectCode::DeadlineExceeded,
            StatusCode::GATEWAY_TIMEOUT,
        ),
        (
            ErrorKind::Cancelled,
            ConnectCode::Canceled,
            StatusCode::REQUEST_TIMEOUT,
        ),
        (
            ErrorKind::Protocol,
            ConnectCode::InvalidArgument,
            StatusCode::BAD_REQUEST,
        ),
        (
            ErrorKind::Provider,
            ConnectCode::Unavailable,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            ErrorKind::Storage,
            ConnectCode::Internal,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            ErrorKind::Internal,
            ConnectCode::Internal,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            ErrorKind::Other,
            ConnectCode::Unknown,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ];

    for (kind, expected_code, expected_status) in cases {
        let secret = Uuid::new_v4().simple().to_string();
        let corr = Uuid::new_v4();
        let report = ErrorReport::new(kind, format!("request failed with Bearer {secret}"))
            .caused_by(ErrorReport::new(
                ErrorKind::Unavailable,
                format!("upstream returned ?token={secret}&ok=1"),
            ))
            .with_correlation(corr);

        let connect = ConnectError::from_report(&report);
        assert_eq!(connect.code, expected_code);
        assert_eq!(connect.code.http_status(), expected_status);
        assert!(
            !connect.message.contains(&secret),
            "secret leaked in message"
        );
        assert_eq!(connect.details.len(), 1);
        assert_eq!(connect.details[0].detail_type, ERROR_DETAIL_TYPE);
        assert_eq!(
            connect.details[0].correlation_id.as_deref(),
            Some(corr.to_string().as_str())
        );
        assert_eq!(connect.details[0].causes.len(), 1);
        assert!(
            !connect.details[0].causes[0].message.contains(&secret),
            "secret leaked in cause"
        );
    }

    // SecretToken Debug never prints the secret value.
    let raw = Uuid::new_v4().simple().to_string();
    let token = SecretToken::new(raw.clone());
    assert!(!format!("{token:?}").contains(&raw));
}
