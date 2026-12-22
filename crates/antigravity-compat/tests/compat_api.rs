use a206_antigravity_compat::{
    ANTIGRAVITY_CSRF_HEADER, AgentErrorDetail, CODEIUM_CSRF_HEADER, CONNECT_TIMEOUT_HEADER,
    CatalogModel, CompatBackend, CompatConfig, ConnectCode, ConnectError, CreateConversationParams,
    DEFAULT_MAX_FRAME_LEN, ERROR_DETAIL_TYPE, EndStreamEnvelope, EnvelopeDecoder, EnvelopeError,
    ErrorCauseDetail, ErrorDetailDecodeError, ExposureMode, FLAG_COMPRESSED, FLAG_DATA,
    FLAG_END_STREAM, HealthStatus, ListConversationsParams, ListConversationsResult,
    LogChunkStream, RemoteConfig, SecretToken, SecurityConfigError, UpdateConversationParams,
    build_router, encode_data_json, encode_frame,
    proto::{
        ConversationMetadata, ConversationRunState, ConversationState, CreateConversationResponse,
        DeleteConversationResponse, GetAllPluginsResponse, GetSidecarEventsResponse,
        GetSidecarLogsRequest, GetSidecarsResponse, HealthResponse, ListConversationsResponse,
        ListSidecarLogFilesResponse, McpServerConnectionStatus, McpServerDescriptor,
        PluginDescriptor, PluginKind, PluginSource, RefreshMcpServersResponse, SidecarDescriptor,
        SidecarEvent, SidecarKind, SidecarLogChunk, SidecarLogFile, SidecarStatus, UpdateMask,
    },
    resolve_model_alias,
};
use a206_core::{ErrorKind, ErrorReport, ModelKey, RunState};
use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, Version, header},
};
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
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
    create_calls: AtomicUsize,
    delete_calls: AtomicUsize,
    stream_calls: AtomicUsize,
    verify_session_calls: AtomicUsize,
    create_delay: Mutex<Option<Duration>>,
    verify_session_delay: Mutex<Option<Duration>>,
    sealed_check_delay: Mutex<Option<Duration>>,
    stream_chunk_delays: Mutex<Vec<Duration>>,
    get_conversation_override_error: Mutex<Option<ErrorReport>>,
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
            create_calls: AtomicUsize::new(0),
            delete_calls: AtomicUsize::new(0),
            stream_calls: AtomicUsize::new(0),
            verify_session_calls: AtomicUsize::new(0),
            create_delay: Mutex::new(None),
            verify_session_delay: Mutex::new(None),
            sealed_check_delay: Mutex::new(None),
            stream_chunk_delays: Mutex::new(Vec::new()),
            get_conversation_override_error: Mutex::new(None),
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
        let delay = *self.sealed_check_delay.lock().unwrap();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        self.sealed.load(Ordering::SeqCst)
    }

    async fn health(&self) -> Result<HealthStatus, ErrorReport> {
        Ok(HealthStatus {
            version: self.version.clone(),
            gateway_ready: self.gateway_ready.load(Ordering::SeqCst),
        })
    }

    async fn verify_remote_session(&self, bearer_token: &str) -> Result<bool, ErrorReport> {
        self.verify_session_calls.fetch_add(1, Ordering::SeqCst);
        let delay = *self.verify_session_delay.lock().unwrap();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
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
        self.create_calls.fetch_add(1, Ordering::SeqCst);
        let delay = *self.create_delay.lock().unwrap();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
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
            last_error: None,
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
        if let Some(err) = self.get_conversation_override_error.lock().unwrap().clone() {
            return Err(err);
        }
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
        self.delete_calls.fetch_add(1, Ordering::SeqCst);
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
        self.stream_calls.fetch_add(1, Ordering::SeqCst);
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
        let delays = self.stream_chunk_delays.lock().unwrap().clone();
        if delays.is_empty() {
            return Ok(Box::pin(futures_util::stream::iter(limited)));
        }
        let stream = futures_util::stream::unfold(
            (limited.into_iter(), delays.into_iter()),
            |(mut items_iter, mut delays_iter)| async move {
                let item = items_iter.next()?;
                if let Some(delay) = delays_iter.next()
                    && !delay.is_zero()
                {
                    tokio::time::sleep(delay).await;
                }
                Some((item, (items_iter, delays_iter)))
            },
        );
        Ok(Box::pin(stream))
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
    let detail = err.details[0].decode_agent_detail().unwrap();
    assert_eq!(
        detail.correlation_id.as_deref(),
        Some(corr.to_string().as_str())
    );
    assert_eq!(detail.causes.len(), 1);
    assert_eq!(detail.causes[0].message, "backing file rotated");
}

#[tokio::test]
async fn get_sidecar_logs_rejects_oversized_request_and_response_frames() {
    let harness = TestHarness::loopback_with_max_frame(256);

    // Oversized request frame header (> 256 bytes) is rejected cleanly as an
    // admitted streaming end-stream error envelope (HTTP 200 + 0x02 trailer).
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
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/connect+json"
    );
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    let mut decoder = EnvelopeDecoder::new(256);
    let frames = decoder.feed(&raw).unwrap();
    decoder.finish().unwrap();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_end_stream());
    let trailer: EndStreamEnvelope = frames[0].decode_json().unwrap();
    let err = trailer.error.expect("oversized request error trailer");
    assert_eq!(err.code, ConnectCode::ResourceExhausted);
    assert!(!err.details.is_empty());
    let detail = err.details[0].decode_agent_detail().unwrap();
    assert_eq!(detail.kind, "Protocol");
    assert!(detail.correlation_id.is_some());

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

    // Sealed environment refusal (ENV-007) -> 400 failed_precondition on EVERY endpoint.
    harness.backend.sealed.store(true, Ordering::SeqCst);
    let (status, body) = harness.get("/healthz").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let err: ConnectError = serde_json::from_slice(&body).unwrap();
    assert_eq!(err.code, ConnectCode::FailedPrecondition);

    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/ListConversations",
            &json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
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
            StatusCode::from_u16(499).unwrap(),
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
        assert!(
            !connect.details[0].value.is_empty(),
            "Connect detail value must be non-empty base64 protobuf"
        );
        let decoded = connect.details[0].decode_agent_detail().unwrap();
        assert_eq!(
            decoded.correlation_id.as_deref(),
            Some(corr.to_string().as_str())
        );
        assert_eq!(decoded.causes.len(), 1);
        assert!(
            !decoded.causes[0].message.contains(&secret),
            "secret leaked in protobuf cause"
        );
        if let Some(debug) = &connect.details[0].debug {
            assert!(
                !debug.to_string().contains(&secret),
                "secret leaked in debug JSON"
            );
        }
    }

    // SecretToken Debug never prints the secret value.
    let raw = Uuid::new_v4().simple().to_string();
    let token = SecretToken::new(raw.clone());
    assert!(!format!("{token:?}").contains(&raw));
}

// ---------------------------------------------------------------------------
// 6. PR #383 regression tests (all 8 Devin review findings)
// ---------------------------------------------------------------------------

/// Strict Connect-ES-compatible wire validator for JSON error objects.
///
/// Connect-ES rejects the entire error envelope (falling back to `unknown`)
/// if any `details` entry omits a string `value` or carries invalid base64.
fn decode_connect_es_wire_error(raw_json: &[u8]) -> (ConnectError, Vec<AgentErrorDetail>) {
    let val: Value = serde_json::from_slice(raw_json).expect("valid JSON error object");
    let obj = val.as_object().expect("Connect error must be JSON object");
    assert!(
        obj.get("code").and_then(Value::as_str).is_some(),
        "Connect error must include string code"
    );
    if let Some(msg) = obj.get("message") {
        assert!(msg.is_string(), "Connect error message must be a string");
    }
    let mut decoded_details = Vec::new();
    if let Some(details) = obj.get("details") {
        let arr = details
            .as_array()
            .expect("Connect error details must be an array");
        for entry in arr {
            let entry_obj = entry
                .as_object()
                .expect("Connect error detail must be a JSON object");
            let detail_type = entry_obj
                .get("type")
                .and_then(Value::as_str)
                .expect("Connect detail requires string `type`");
            assert!(!detail_type.is_empty());
            let value_b64 = entry_obj
                .get("value")
                .and_then(Value::as_str)
                .expect("Connect detail requires string `value` (base64 protobuf)");
            assert!(
                !value_b64.contains('='),
                "Connect protocol specifies unpadded base64 for detail.value"
            );
        }
    }
    let parsed: ConnectError = serde_json::from_slice(raw_json).expect("ConnectError parse");
    for detail in &parsed.details {
        let proto = detail
            .decode_agent_detail()
            .expect("detail.value must decode as agent206.error.v1.ErrorDetail protobuf");
        if let Some(debug) = &detail.debug {
            let from_debug: AgentErrorDetail =
                serde_json::from_value(debug.clone()).expect("debug mirrors AgentErrorDetail");
            assert_eq!(from_debug, proto, "debug JSON must match protobuf value");
        }
        decoded_details.push(proto);
    }
    (parsed, decoded_details)
}

/// Finding 1: Connect error details carry standard `type` + unpadded base64
/// protobuf `value` (+ optional `debug`) on both unary errors and stream trailers.
#[tokio::test]
async fn connect_error_details_wire_format_unary_and_streaming() {
    let harness = TestHarness::loopback();

    // 1. Unary error with correlation ID and nested causes.
    let corr = Uuid::new_v4();
    *harness
        .backend
        .get_conversation_override_error
        .lock()
        .unwrap() = Some(
        ErrorReport::new(ErrorKind::Unavailable, "storage shard offline")
            .caused_by(ErrorReport::new(ErrorKind::Storage, "wal segment locked"))
            .with_correlation(corr),
    );
    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/GetConversation",
            &json!({ "conversation_id": "conv-1" }),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (err, details) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::Unavailable);
    assert_eq!(err.message, "storage shard offline");
    assert_eq!(details.len(), 1);
    assert_eq!(details[0].kind, "Unavailable");
    assert_eq!(
        details[0].correlation_id.as_deref(),
        Some(corr.to_string().as_str())
    );
    assert_eq!(
        details[0].causes,
        vec![ErrorCauseDetail {
            kind: "Storage".to_owned(),
            message: "wal segment locked".to_owned(),
        }]
    );

    // 2. Streaming end-stream trailer error (missing sidecar -> 200 OK + 0x02 trailer).
    let req_bytes = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id: format!("missing-{}", Uuid::new_v4().simple()),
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
    let mut decoder = EnvelopeDecoder::default();
    let frames = decoder.feed(&raw).unwrap();
    decoder.finish().unwrap();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_end_stream());

    let trailer_val: Value = serde_json::from_slice(&frames[0].payload).unwrap();
    let err_raw = serde_json::to_vec(trailer_val.get("error").expect("trailer.error")).unwrap();
    let (stream_err, stream_details) = decode_connect_es_wire_error(&err_raw);
    assert_eq!(stream_err.code, ConnectCode::NotFound);
    assert_eq!(stream_details.len(), 1);
    assert_eq!(stream_details[0].kind, "NotFound");
    assert!(stream_details[0].correlation_id.is_some());

    // 3. Fallback correlation ID is encoded into both protobuf value and debug JSON.
    let fallback_corr = Uuid::new_v4();
    let bare_report = ErrorReport::new(ErrorKind::NotFound, "no correlation on report");
    let with_fallback = ConnectError::from_report_with_correlation(&bare_report, fallback_corr);
    let encoded_fallback = serde_json::to_vec(&with_fallback).unwrap();
    let (_, fallback_details) = decode_connect_es_wire_error(&encoded_fallback);
    assert_eq!(
        fallback_details[0].correlation_id.as_deref(),
        Some(fallback_corr.to_string().as_str())
    );

    // 4. Protobuf decoder skips unknown future fields and rejects truncated payloads.
    let sample = AgentErrorDetail {
        kind: "Internal".to_owned(),
        correlation_id: Some(corr.to_string()),
        causes: vec![ErrorCauseDetail {
            kind: "Storage".to_owned(),
            message: "disk full".to_owned(),
        }],
    };
    let mut with_unknown = sample.encode_proto();
    // Append unknown field #99 wire type 0 (varint 42).
    with_unknown.extend_from_slice(&[((99u8 << 3) & 0x7f) | 0x80, (99u8 >> 4), 42]);
    assert_eq!(
        AgentErrorDetail::decode_proto(&with_unknown).unwrap(),
        sample
    );
    assert!(matches!(
        AgentErrorDetail::decode_proto(&[0x0a, 0x05, b'a', b'b']),
        Err(ErrorDetailDecodeError::TruncatedProtobuf)
    ));
}

/// Finding 2: HTTP/2 `:authority` (stored in request URI) is accepted as the
/// effective host when `Host` is absent, conflicting values are rejected,
/// forwarded headers are ignored, and HTTP/1.1 still requires `Host`.
#[tokio::test]
async fn http2_authority_fallback_and_conflict_rejection() {
    let remote_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), 8443);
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

    // HTTP/2 with allowlisted `:authority` and no `Host` header succeeds.
    let req = Request::builder()
        .version(Version::HTTP_2)
        .method(Method::GET)
        .uri("https://gw.test:8443/healthz")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );

    // HTTP/2 with allowlisted `:authority`, matching https:// Origin, no `Host` succeeds.
    let req = Request::builder()
        .version(Version::HTTP_2)
        .method(Method::GET)
        .uri("https://gw.test:8443/healthz")
        .header(header::ORIGIN, "https://gw.test:8443")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );

    // HTTP/2 with matching `:authority` and `Host` succeeds.
    let req = Request::builder()
        .version(Version::HTTP_2)
        .method(Method::GET)
        .uri("https://gw.test:8443/healthz")
        .header(header::HOST, "gw.test:8443")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );

    // HTTP/2 with disallowed `:authority` and no `Host` -> 421 Misdirected Request.
    let req = Request::builder()
        .version(Version::HTTP_2)
        .method(Method::GET)
        .uri("https://evil.test:8443/healthz")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::MISDIRECTED_REQUEST
    );

    // HTTP/2 with conflicting `:authority` and `Host` -> 421 Misdirected Request.
    for (uri, host) in [
        ("https://gw.test:8443/healthz", "evil.test:8443"),
        ("https://evil.test:8443/healthz", "gw.test:8443"),
    ] {
        let req = Request::builder()
            .version(Version::HTTP_2)
            .method(Method::GET)
            .uri(uri)
            .header(header::HOST, host)
            .header(header::AUTHORIZATION, format!("Bearer {session}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router.clone().oneshot(req).await.unwrap().status(),
            StatusCode::MISDIRECTED_REQUEST
        );
    }

    // Forwarded headers are never trusted to bypass host allowlisting.
    let req = Request::builder()
        .version(Version::HTTP_2)
        .method(Method::GET)
        .uri("https://evil.test:8443/healthz")
        .header("x-forwarded-host", "gw.test:8443")
        .header("forwarded", "host=gw.test:8443")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::MISDIRECTED_REQUEST
    );

    // HTTP/1.1 without a `Host` header is rejected even if URI has an authority.
    let req = Request::builder()
        .version(Version::HTTP_11)
        .method(Method::GET)
        .uri("https://gw.test:8443/healthz")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::MISDIRECTED_REQUEST
    );

    // Duplicate `Host` headers are rejected.
    let req = Request::builder()
        .version(Version::HTTP_11)
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, "gw.test:8443")
        .header(header::HOST, "gw.test:8443")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::MISDIRECTED_REQUEST
    );

    // Loopback HTTP/2 `:authority` also works without explicit `Host`.
    let loopback = TestHarness::loopback();
    let req = Request::builder()
        .version(Version::HTTP_2)
        .method(Method::GET)
        .uri(format!("http://{}/healthz", loopback.host))
        .header(CODEIUM_CSRF_HEADER, &loopback.csrf_token)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        loopback.router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );
}

/// Finding 3a: `Connect-Timeout-Ms: 0` and invalid values are rejected before
/// invoking the backend on both unary mutations and streaming RPCs.
#[tokio::test]
async fn connect_timeout_ms_zero_and_invalid_never_invoke_backend() {
    let harness = TestHarness::loopback();

    // Seed one conversation to verify DeleteConversation with timeout=0 leaves it intact.
    let existing: CreateConversationResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/CreateConversation",
            &json!({ "title": "Protected" }),
        )
        .await;
    assert_eq!(harness.backend.create_calls.load(Ordering::SeqCst), 1);

    // CreateConversation with Connect-Timeout-Ms: 0 -> 504 deadline_exceeded, backend untouched.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/CreateConversation")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .header(CONNECT_TIMEOUT_HEADER, "0")
        .body(Body::from(r#"{"title":"Expired"}"#))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let (err, _) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::DeadlineExceeded);
    assert_eq!(harness.backend.create_calls.load(Ordering::SeqCst), 1);

    // DeleteConversation with Connect-Timeout-Ms: 0 -> 504 deadline_exceeded, conversation preserved.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/DeleteConversation")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .header(CONNECT_TIMEOUT_HEADER, "0")
        .body(Body::from(
            serde_json::to_vec(&json!({ "conversation_id": existing.conversation_id })).unwrap(),
        ))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let (err, _) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::DeadlineExceeded);
    assert_eq!(harness.backend.delete_calls.load(Ordering::SeqCst), 0);
    let still_there: ConversationMetadata = harness
        .post_json_ok(
            "/product.v1.ConversationService/GetConversation",
            &json!({ "conversation_id": existing.conversation_id }),
        )
        .await;
    assert_eq!(still_there.title, "Protected");

    // Streaming GetSidecarLogs with Connect-Timeout-Ms: 0 -> 200 OK + 0x02 deadline_exceeded.
    let req_bytes = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id: "worker-1".to_owned(),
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
        .header(CONNECT_TIMEOUT_HEADER, "0")
        .body(Body::from(req_bytes.clone()))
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
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_end_stream());
    let trailer: EndStreamEnvelope = frames[0].decode_json().unwrap();
    assert_eq!(trailer.error.unwrap().code, ConnectCode::DeadlineExceeded);
    assert_eq!(harness.backend.stream_calls.load(Ordering::SeqCst), 0);

    // Invalid Connect-Timeout-Ms values -> invalid_argument on unary & streaming.
    for bad in ["", "-1", "+50", "abc", "12345678901"] {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/product.v1.ConversationService/CreateConversation")
            .header(header::HOST, &harness.host)
            .header(header::CONTENT_TYPE, "application/json")
            .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
            .header(CONNECT_TIMEOUT_HEADER, bad)
            .body(Body::from(r#"{"title":"InvalidTimeout"}"#))
            .unwrap();
        let resp = harness.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "bad timeout {bad}");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let (err, _) = decode_connect_es_wire_error(&body);
        assert_eq!(err.code, ConnectCode::InvalidArgument);

        let stream_req = Request::builder()
            .method(Method::POST)
            .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
            .header(header::HOST, &harness.host)
            .header(header::CONTENT_TYPE, "application/connect+json")
            .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
            .header(CONNECT_TIMEOUT_HEADER, bad)
            .body(Body::from(req_bytes.clone()))
            .unwrap();
        let stream_resp = harness.router.clone().oneshot(stream_req).await.unwrap();
        assert_eq!(stream_resp.status(), StatusCode::OK);
        let raw = stream_resp.into_body().collect().await.unwrap().to_bytes();
        let mut dec = EnvelopeDecoder::default();
        let frames = dec.feed(&raw).unwrap();
        dec.finish().unwrap();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].is_end_stream());
        let trailer: EndStreamEnvelope = frames[0].decode_json().unwrap();
        assert_eq!(trailer.error.unwrap().code, ConnectCode::InvalidArgument);
    }
    assert_eq!(harness.backend.create_calls.load(Ordering::SeqCst), 1);
    assert_eq!(harness.backend.stream_calls.load(Ordering::SeqCst), 0);
}

/// Finding 3b: Positive `Connect-Timeout-Ms` deadlines are enforced across
/// unary processing and mid-stream chunk delivery (deterministic paused time).
#[tokio::test(start_paused = true)]
async fn connect_timeout_ms_enforces_positive_deadlines_on_unary_and_streaming() {
    let harness = TestHarness::loopback();

    // Slow unary RPC exceeds 50ms deadline -> 504 deadline_exceeded.
    *harness.backend.create_delay.lock().unwrap() = Some(Duration::from_millis(500));
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/CreateConversation")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .header(CONNECT_TIMEOUT_HEADER, "50")
        .body(Body::from(r#"{"title":"TooSlow"}"#))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let (err, _) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::DeadlineExceeded);

    // Same unary RPC within 1000ms deadline succeeds.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/CreateConversation")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .header(CONNECT_TIMEOUT_HEADER, "1000")
        .body(Body::from(r#"{"title":"FastEnough"}"#))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Streaming RPC: chunk 1 arrives at 10ms, chunk 2 stalls 500ms past 50ms deadline.
    let sidecar_id = format!("slow-{}", Uuid::new_v4().simple());
    harness.backend.sidecar_log_streams.lock().unwrap().insert(
        sidecar_id.clone(),
        vec![
            Ok(SidecarLogChunk {
                sidecar_id: sidecar_id.clone(),
                seq: 1,
                timestamp_ms: 1_700_000_010_000,
                stream: "stdout".to_owned(),
                line: "first line before deadline".to_owned(),
            }),
            Ok(SidecarLogChunk {
                sidecar_id: sidecar_id.clone(),
                seq: 2,
                timestamp_ms: 1_700_000_011_000,
                stream: "stdout".to_owned(),
                line: "never delivered".to_owned(),
            }),
        ],
    );
    *harness.backend.stream_chunk_delays.lock().unwrap() =
        vec![Duration::from_millis(10), Duration::from_millis(500)];

    let req_bytes = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id,
            file_name: None,
            tail_lines: None,
            follow: true,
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
        .header(CONNECT_TIMEOUT_HEADER, "50")
        .body(Body::from(req_bytes))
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
    let chunk: SidecarLogChunk = frames[0].decode_json().unwrap();
    assert_eq!(chunk.line, "first line before deadline");
    let trailer_val: Value = serde_json::from_slice(&frames[1].payload).unwrap();
    let err_raw = serde_json::to_vec(trailer_val.get("error").unwrap()).unwrap();
    let (stream_err, _) = decode_connect_es_wire_error(&err_raw);
    assert_eq!(stream_err.code, ConnectCode::DeadlineExceeded);
}

/// Finding 4: ProtoJSON quoted `sinceCursor` / `since_cursor` deserialization
/// (including large 64-bit cursors > 2^53) and rejection of invalid strings.
#[tokio::test]
async fn get_sidecar_events_accepts_protojson_quoted_and_numeric_cursors() {
    let harness = TestHarness::loopback();
    let sidecar_id = format!("events-{}", Uuid::new_v4().simple());
    let big_cursor: u64 = 9_007_199_254_740_995; // > 2^53 - 1
    harness.backend.sidecar_events.lock().unwrap().insert(
        sidecar_id.clone(),
        vec![
            SidecarEvent {
                cursor: 1,
                timestamp_ms: 1_700_000_000_100,
                level: "info".to_owned(),
                event_type: "ev1".to_owned(),
                message: "first".to_owned(),
            },
            SidecarEvent {
                cursor: 2,
                timestamp_ms: 1_700_000_000_200,
                level: "info".to_owned(),
                event_type: "ev2".to_owned(),
                message: "second".to_owned(),
            },
            SidecarEvent {
                cursor: big_cursor,
                timestamp_ms: 1_700_000_000_300,
                level: "info".to_owned(),
                event_type: "ev3".to_owned(),
                message: "above js safe int".to_owned(),
            },
            SidecarEvent {
                cursor: u64::MAX,
                timestamp_ms: 1_700_000_000_400,
                level: "info".to_owned(),
                event_type: "ev4".to_owned(),
                message: "u64 max".to_owned(),
            },
        ],
    );

    // Page 1 (no cursor) -> cursor 1.
    let page1: GetSidecarEventsResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/GetSidecarEvents",
            &json!({ "sidecarId": sidecar_id, "limit": 1 }),
        )
        .await;
    assert_eq!(page1.next_cursor, Some(1));

    // Page 2 using ProtoJSON-quoted `sinceCursor` derived from previous `next_cursor`.
    let page2: GetSidecarEventsResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/GetSidecarEvents",
            &json!({
                "sidecarId": sidecar_id,
                "sinceCursor": page1.next_cursor.unwrap().to_string(),
                "limit": 1
            }),
        )
        .await;
    assert_eq!(page2.events.len(), 1);
    assert_eq!(page2.events[0].cursor, 2);

    // Page 3 using quoted `since_cursor` -> returns big_cursor event.
    let page3: GetSidecarEventsResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/GetSidecarEvents",
            &json!({
                "sidecar_id": sidecar_id,
                "since_cursor": "2",
                "limit": 1
            }),
        )
        .await;
    assert_eq!(page3.events.len(), 1);
    assert_eq!(page3.events[0].cursor, big_cursor);

    // Page 4 using quoted >2^53 cursor -> returns u64::MAX event without precision loss.
    let page4: GetSidecarEventsResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/GetSidecarEvents",
            &json!({
                "sidecarId": sidecar_id,
                "sinceCursor": big_cursor.to_string(),
                "limit": 1
            }),
        )
        .await;
    assert_eq!(page4.events.len(), 1);
    assert_eq!(page4.events[0].cursor, u64::MAX);

    // Explicit `sinceCursor: null` returns from the beginning.
    let from_start: GetSidecarEventsResponse = harness
        .post_json_ok(
            "/exa.language_server_pb.LanguageServerService/GetSidecarEvents",
            &json!({ "sidecarId": sidecar_id, "sinceCursor": null, "limit": 1 }),
        )
        .await;
    assert_eq!(from_start.events[0].cursor, 1);

    // Invalid string / negative cursors are rejected with 400 invalid_argument.
    for bad in [
        json!("-1"),
        json!("+2"),
        json!("abc"),
        json!(""),
        json!("99999999999999999999999999"),
        json!(-5),
    ] {
        let (status, body) = harness
            .post_json(
                "/exa.language_server_pb.LanguageServerService/GetSidecarEvents",
                &json!({ "sidecarId": sidecar_id, "sinceCursor": bad }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "bad cursor {bad}");
        let (err, _) = decode_connect_es_wire_error(&body);
        assert_eq!(err.code, ConnectCode::InvalidArgument);
    }
}

/// Finding 5: Admitted `GetSidecarLogs` streaming requests return HTTP 200 with
/// an `application/connect+json` `0x02` end-stream error envelope for every
/// request/framing validation failure, while HTTP negotiation failures stay 415.
#[tokio::test]
async fn get_sidecar_logs_validation_errors_use_connect_end_stream_trailers() {
    let harness = TestHarness::loopback();

    let empty_id_frame = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id: "   ".to_owned(),
            file_name: None,
            tail_lines: None,
            follow: false,
        },
        DEFAULT_MAX_FRAME_LEN,
    )
    .unwrap();
    let bad_json_frame =
        encode_frame(FLAG_DATA, b"{not valid json", DEFAULT_MAX_FRAME_LEN).unwrap();
    let wrong_flag_frame = encode_frame(FLAG_END_STREAM, b"{}", DEFAULT_MAX_FRAME_LEN).unwrap();
    let double_frame = [empty_id_frame.as_slice(), empty_id_frame.as_slice()].concat();

    let cases: [(&str, Vec<u8>, ConnectCode); 8] = [
        (
            "empty sidecar_id",
            empty_id_frame,
            ConnectCode::InvalidArgument,
        ),
        (
            "compressed flag 0x01",
            vec![FLAG_COMPRESSED, 0, 0, 0, 2, b'{', b'}'],
            ConnectCode::Unimplemented,
        ),
        (
            "unknown flag 0x04",
            vec![0x04, 0, 0, 0, 2, b'{', b'}'],
            ConnectCode::InvalidArgument,
        ),
        (
            "truncated frame",
            vec![FLAG_DATA, 0, 0, 0, 10, b'{', b'}'],
            ConnectCode::InvalidArgument,
        ),
        (
            "invalid json payload",
            bad_json_frame,
            ConnectCode::InvalidArgument,
        ),
        (
            "end-stream flag in request",
            wrong_flag_frame,
            ConnectCode::InvalidArgument,
        ),
        (
            "zero frames (empty body)",
            Vec::new(),
            ConnectCode::InvalidArgument,
        ),
        (
            "multiple request frames",
            double_frame,
            ConnectCode::InvalidArgument,
        ),
    ];

    for (label, payload, expected_code) in cases {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
            .header(header::HOST, &harness.host)
            .header(header::CONTENT_TYPE, "application/connect+json")
            .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
            .body(Body::from(payload))
            .unwrap();
        let resp = harness.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "case: {label}");
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/connect+json",
            "case: {label}"
        );
        let raw = resp.into_body().collect().await.unwrap().to_bytes();
        let mut decoder = EnvelopeDecoder::default();
        let frames = decoder.feed(&raw).unwrap();
        decoder.finish().unwrap();
        assert_eq!(frames.len(), 1, "case: {label}");
        assert!(frames[0].is_end_stream(), "case: {label}");
        let trailer_val: Value = serde_json::from_slice(&frames[0].payload).unwrap();
        let err_raw = serde_json::to_vec(trailer_val.get("error").unwrap()).unwrap();
        let (err, details) = decode_connect_es_wire_error(&err_raw);
        assert_eq!(err.code, expected_code, "case: {label}");
        assert!(!details.is_empty(), "case: {label}");
    }
}

/// Finding 6: All 16 unary Connect error codes map to their canonical Connect
/// protocol HTTP statuses (`canceled` -> 499, `failed_precondition` -> 400, etc.).
#[tokio::test]
async fn unary_connect_http_status_codes_match_connect_spec() {
    let expected = [
        (ConnectCode::Canceled, 499u16),
        (ConnectCode::Unknown, 500),
        (ConnectCode::InvalidArgument, 400),
        (ConnectCode::DeadlineExceeded, 504),
        (ConnectCode::NotFound, 404),
        (ConnectCode::AlreadyExists, 409),
        (ConnectCode::PermissionDenied, 403),
        (ConnectCode::ResourceExhausted, 429),
        (ConnectCode::FailedPrecondition, 400),
        (ConnectCode::Aborted, 409),
        (ConnectCode::OutOfRange, 400),
        (ConnectCode::Unimplemented, 501),
        (ConnectCode::Internal, 500),
        (ConnectCode::Unavailable, 503),
        (ConnectCode::DataLoss, 500),
        (ConnectCode::Unauthenticated, 401),
    ];
    for (code, status_u16) in expected {
        assert_eq!(
            code.http_status().as_u16(),
            status_u16,
            "ConnectCode::{code:?} must map to HTTP {status_u16}"
        );
    }

    // End-to-end unary canceled backend error -> HTTP 499 + `canceled`.
    let harness = TestHarness::loopback();
    *harness
        .backend
        .get_conversation_override_error
        .lock()
        .unwrap() = Some(ErrorReport::new(
        ErrorKind::Cancelled,
        "conversation operation canceled by caller",
    ));
    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/GetConversation",
            &json!({ "conversation_id": "conv-cancel" }),
        )
        .await;
    assert_eq!(status.as_u16(), 499);
    let (err, _) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::Canceled);
}

/// Finding 7: Case-insensitive `Bearer` authentication scheme on both loopback
/// and remote HTTPS broker-session listeners.
#[tokio::test]
async fn bearer_auth_scheme_is_case_insensitive_on_loopback_and_remote() {
    let loopback = TestHarness::loopback();
    for header_val in [
        format!("bearer {}", loopback.csrf_token),
        format!("BEARER {}", loopback.csrf_token),
        format!("BeArEr {}", loopback.csrf_token),
        format!("bearer   {}", loopback.csrf_token),
    ] {
        let req = Request::builder()
            .method(Method::GET)
            .uri("/healthz")
            .header(header::HOST, &loopback.host)
            .header(header::AUTHORIZATION, &header_val)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            loopback.router.clone().oneshot(req).await.unwrap().status(),
            StatusCode::OK,
            "loopback should accept {header_val:?}"
        );
    }

    for invalid_val in [
        "bearer ".to_owned(),
        "bearer   ".to_owned(),
        format!("Basic {}", loopback.csrf_token),
        format!("Bearer{}", loopback.csrf_token),
    ] {
        let req = Request::builder()
            .method(Method::GET)
            .uri("/healthz")
            .header(header::HOST, &loopback.host)
            .header(header::AUTHORIZATION, &invalid_val)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            loopback.router.clone().oneshot(req).await.unwrap().status(),
            StatusCode::UNAUTHORIZED,
            "loopback should reject {invalid_val:?}"
        );
    }

    // Remote HTTPS mode with lowercase `bearer` scheme.
    let remote_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), 8443);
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

    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .header(header::HOST, "gw.test:8443")
        .header(header::AUTHORIZATION, format!("bearer {session}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );
}

/// Finding 8: `update_mask` deduplicates repeated paths and applies each field
/// once without cloning amplification.
#[tokio::test]
async fn update_mask_deduplicates_repeated_fields() {
    assert_eq!(
        UpdateMask::Paths(vec![
            "title".into(),
            " title ".into(),
            "tags".into(),
            "title".into(),
            "tags".into(),
        ])
        .into_paths(),
        vec!["title", "tags"]
    );
    assert_eq!(
        UpdateMask::Csv("title, tags, title, , tags".into()).into_paths(),
        vec!["title", "tags"]
    );
    assert_eq!(
        UpdateMask::Object {
            paths: vec!["starred".into(), "starred".into(), "archived".into()],
        }
        .into_paths(),
        vec!["starred", "archived"]
    );

    let harness = TestHarness::loopback();
    let created: CreateConversationResponse = harness
        .post_json_ok(
            "/product.v1.ConversationService/CreateConversation",
            &json!({ "title": "Initial", "tags": ["a"], "group_id": "g0" }),
        )
        .await;

    // Repeat fields thousands of times (including aliases) alongside large values.
    let mut repeated_mask = Vec::with_capacity(6_000);
    for _ in 0..2_000 {
        repeated_mask.push("title");
        repeated_mask.push("tags");
        repeated_mask.push("group_id");
        repeated_mask.push("groupId");
    }
    let big_title = "T".repeat(16_384);
    let big_tags: Vec<String> = (0..64).map(|i| format!("tag-{i}")).collect();
    let updated: ConversationMetadata = harness
        .post_json_ok(
            "/product.v1.ConversationService/UpdateConversation",
            &json!({
                "conversation_id": created.conversation_id,
                "title": big_title,
                "tags": big_tags,
                "group_id": "g-final",
                "starred": true,
                "update_mask": repeated_mask
            }),
        )
        .await;
    assert_eq!(updated.title, big_title);
    assert_eq!(updated.tags, big_tags);
    assert_eq!(updated.group_id.as_deref(), Some("g-final"));
    assert!(!updated.starred, "unmasked field must remain unchanged");

    // Unknown field after duplicates is still rejected.
    let (status, body) = harness
        .post_json(
            "/product.v1.ConversationService/UpdateConversation",
            &json!({
                "conversation_id": created.conversation_id,
                "title": "Nope",
                "update_mask": ["title", "title", "bogus"]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (err, _) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::InvalidArgument);
}

/// Review follow-up 1: Admitted `GetSidecarLogs` requests whose full body
/// exceeds `DefaultBodyLimit` still return HTTP 200 with a Connect `0x02`
/// `resource_exhausted` end-stream error trailer instead of Axum's plain 413,
/// while keeping the extractor limit active.
#[tokio::test]
async fn get_sidecar_logs_complete_over_limit_body_returns_resource_exhausted_trailer() {
    // 1. Default 1 MiB limits with a complete (1 MiB + 1)-byte payload
    // (total HTTP body = 1 MiB + 6 bytes > DefaultBodyLimit of 1 MiB + 5).
    let harness = TestHarness::loopback();
    let payload_len = DEFAULT_MAX_FRAME_LEN + 1;
    let mut full_over_limit = Vec::with_capacity(5 + payload_len);
    full_over_limit.push(FLAG_DATA);
    full_over_limit.extend_from_slice(&(payload_len as u32).to_be_bytes());
    full_over_limit.resize(5 + payload_len, b'a');

    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(CODEIUM_CSRF_HEADER, &harness.csrf_token)
        .body(Body::from(full_over_limit.clone()))
        .unwrap();
    let resp = harness.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/connect+json"
    );
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    let mut decoder = EnvelopeDecoder::default();
    let frames = decoder.feed(&raw).unwrap();
    decoder.finish().unwrap();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_end_stream());
    let trailer_val: Value = serde_json::from_slice(&frames[0].payload).unwrap();
    let err_raw = serde_json::to_vec(trailer_val.get("error").unwrap()).unwrap();
    let (err, details) = decode_connect_es_wire_error(&err_raw);
    assert_eq!(err.code, ConnectCode::ResourceExhausted);
    assert_eq!(details.len(), 1);
    assert_eq!(details[0].kind, "Protocol");
    assert!(details[0].correlation_id.is_some());
    assert_eq!(harness.backend.stream_calls.load(Ordering::SeqCst), 0);

    // 2. Unauthenticated complete over-limit body is still rejected with HTTP 401
    // before body extraction (non-admitted transport).
    let unauth_req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, &harness.host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .body(Body::from(full_over_limit))
        .unwrap();
    let unauth_resp = harness.router.clone().oneshot(unauth_req).await.unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // 3. Tight custom body/frame limits (256 bytes each) with complete over-limit body.
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5387);
    let csrf_token = Uuid::new_v4().simple().to_string();
    let tight_config = CompatConfig::loopback(addr, csrf_token.clone())
        .unwrap()
        .with_max_frame_bytes(256)
        .unwrap()
        .with_max_body_bytes(256)
        .unwrap();
    let tight_backend = Arc::new(MockBackend::new());
    let tight_router = build_router(tight_config, tight_backend.clone()).unwrap();

    let mut tight_over = Vec::with_capacity(5 + 257);
    tight_over.push(FLAG_DATA);
    tight_over.extend_from_slice(&(257u32).to_be_bytes());
    tight_over.resize(5 + 257, b'z');

    let tight_req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, "127.0.0.1:5387")
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(CODEIUM_CSRF_HEADER, &csrf_token)
        .body(Body::from(tight_over))
        .unwrap();
    let tight_resp = tight_router.clone().oneshot(tight_req).await.unwrap();
    assert_eq!(tight_resp.status(), StatusCode::OK);
    assert_eq!(
        tight_resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/connect+json"
    );
    let raw = tight_resp.into_body().collect().await.unwrap().to_bytes();
    let mut decoder = EnvelopeDecoder::new(256);
    let frames = decoder.feed(&raw).unwrap();
    decoder.finish().unwrap();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_end_stream());
    let trailer: EndStreamEnvelope = frames[0].decode_json().unwrap();
    assert_eq!(trailer.error.unwrap().code, ConnectCode::ResourceExhausted);
    assert_eq!(tight_backend.stream_calls.load(Ordering::SeqCst), 0);
}

/// Review follow-up 2: `Connect-Timeout-Ms` bounds asynchronous admission
/// (`verify_remote_session` and `is_sealed_environment`) under the same
/// absolute deadline as dispatch, fails closed without calling the handler,
/// and preserves the transport distinction between non-admitted requests and
/// admitted streams.
#[tokio::test(start_paused = true)]
async fn connect_timeout_ms_bounds_async_admission_and_preserves_transport_distinction() {
    let remote_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), 8443);
    let host = "gw.test:8443";
    let config = CompatConfig::remote(remote_addr, true, vec![host.to_owned()], true).unwrap();
    let backend = Arc::new(MockBackend::new());
    let session = Uuid::new_v4().simple().to_string();
    backend
        .valid_remote_sessions
        .lock()
        .unwrap()
        .insert(session.clone());
    let sidecar_id = format!("remote-worker-{}", Uuid::new_v4().simple());
    backend.sidecar_log_streams.lock().unwrap().insert(
        sidecar_id.clone(),
        vec![Ok(SidecarLogChunk {
            sidecar_id: sidecar_id.clone(),
            seq: 1,
            timestamp_ms: 1_700_000_020_000,
            stream: "stdout".to_owned(),
            line: "late log line".to_owned(),
        })],
    );
    let router = build_router(config, backend.clone()).unwrap();

    // 1. Unary RPC with 20ms deadline while broker session check takes 100ms ->
    // times out at 20ms (not 100ms), fails closed with 504 deadline_exceeded.
    *backend.verify_session_delay.lock().unwrap() = Some(Duration::from_millis(100));
    let started = tokio::time::Instant::now();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/CreateConversation")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .header(CONNECT_TIMEOUT_HEADER, "20")
        .body(Body::from(r#"{"title":"SlowAuthUnary"}"#))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(started.elapsed(), Duration::from_millis(20));
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let (err, _) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::DeadlineExceeded);
    assert_eq!(backend.verify_session_calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.create_calls.load(Ordering::SeqCst), 0);

    // 2. Streaming GetSidecarLogs with 20ms deadline while broker session check
    // takes 100ms -> times out before admission at 20ms and returns HTTP 504
    // application/json (NOT an admitted 200 OK Connect streaming trailer).
    let stream_req_bytes = encode_data_json(
        &GetSidecarLogsRequest {
            sidecar_id: sidecar_id.clone(),
            file_name: None,
            tail_lines: None,
            follow: true,
        },
        DEFAULT_MAX_FRAME_LEN,
    )
    .unwrap();
    let started = tokio::time::Instant::now();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .header(CONNECT_TIMEOUT_HEADER, "20")
        .body(Body::from(stream_req_bytes.clone()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(started.elapsed(), Duration::from_millis(20));
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let (err, _) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::DeadlineExceeded);
    assert_eq!(backend.stream_calls.load(Ordering::SeqCst), 0);

    // 3. Connect-Timeout-Ms: 0 while broker session check is pending -> returns
    // immediately at 0ms without waiting for the 100ms session check.
    let started = tokio::time::Instant::now();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .header(CONNECT_TIMEOUT_HEADER, "0")
        .body(Body::from(stream_req_bytes.clone()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(backend.stream_calls.load(Ordering::SeqCst), 0);

    // 4. Shared absolute deadline across admission + dispatch:
    // Auth takes 15ms (passes admission), then stream chunk takes 20ms.
    // With a 25ms total deadline, the admitted stream times out at 25ms and
    // returns HTTP 200 + 0x02 deadline_exceeded trailer (admitted transport).
    *backend.verify_session_delay.lock().unwrap() = Some(Duration::from_millis(15));
    *backend.stream_chunk_delays.lock().unwrap() = vec![Duration::from_millis(20)];
    let started = tokio::time::Instant::now();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/exa.language_server_pb.LanguageServerService/GetSidecarLogs")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/connect+json")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .header(CONNECT_TIMEOUT_HEADER, "25")
        .body(Body::from(stream_req_bytes))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/connect+json"
    );
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(started.elapsed(), Duration::from_millis(25));
    let mut decoder = EnvelopeDecoder::default();
    let frames = decoder.feed(&raw).unwrap();
    decoder.finish().unwrap();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].is_end_stream());
    let trailer: EndStreamEnvelope = frames[0].decode_json().unwrap();
    assert_eq!(trailer.error.unwrap().code, ConnectCode::DeadlineExceeded);
    assert_eq!(backend.stream_calls.load(Ordering::SeqCst), 1);

    // 5. Shared absolute deadline on unary RPC: 15ms auth + 20ms handler = 35ms.
    // Fails at 25ms with 25ms timeout; succeeds at 35ms with 50ms timeout.
    *backend.create_delay.lock().unwrap() = Some(Duration::from_millis(20));
    let started = tokio::time::Instant::now();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/CreateConversation")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .header(CONNECT_TIMEOUT_HEADER, "25")
        .body(Body::from(r#"{"title":"SplitBudgetExceeded"}"#))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(started.elapsed(), Duration::from_millis(25));
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);

    let started = tokio::time::Instant::now();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/CreateConversation")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .header(CONNECT_TIMEOUT_HEADER, "50")
        .body(Body::from(r#"{"title":"SplitBudgetOk"}"#))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(started.elapsed(), Duration::from_millis(35));
    assert_eq!(resp.status(), StatusCode::OK);

    // 6. Slow `is_sealed_environment` check is also bounded by the deadline.
    *backend.verify_session_delay.lock().unwrap() = None;
    *backend.create_delay.lock().unwrap() = None;
    *backend.sealed_check_delay.lock().unwrap() = Some(Duration::from_millis(100));
    let create_calls_before = backend.create_calls.load(Ordering::SeqCst);
    let started = tokio::time::Instant::now();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/product.v1.ConversationService/CreateConversation")
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {session}"))
        .header(CONNECT_TIMEOUT_HEADER, "20")
        .body(Body::from(r#"{"title":"SlowSealedCheck"}"#))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(started.elapsed(), Duration::from_millis(20));
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let (err, _) = decode_connect_es_wire_error(&body);
    assert_eq!(err.code, ConnectCode::DeadlineExceeded);
    assert_eq!(
        backend.create_calls.load(Ordering::SeqCst),
        create_calls_before
    );
}

#[test]
fn run_state_cancelling_maps_to_conversation_run_state() {
    assert_eq!(
        ConversationRunState::from(RunState::Idle),
        ConversationRunState::RunStateIdle
    );
    assert_eq!(
        ConversationRunState::from(RunState::Running),
        ConversationRunState::RunStateRunning
    );
    assert_eq!(
        ConversationRunState::from(RunState::Cancelling),
        ConversationRunState::RunStateCancelling
    );
    assert_eq!(
        ConversationRunState::from(RunState::Complete),
        ConversationRunState::RunStateComplete
    );
    assert_eq!(
        ConversationRunState::from(RunState::Failed),
        ConversationRunState::RunStateFailed
    );
    assert_eq!(
        ConversationRunState::from(RunState::Cancelled),
        ConversationRunState::RunStateCancelled
    );
    assert_eq!(
        serde_json::to_value(ConversationRunState::from(RunState::Cancelling)).unwrap(),
        json!("RUN_STATE_CANCELLING")
    );
}
