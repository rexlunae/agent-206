//! Axum router mounting the opt-in Antigravity Connect HTTP+JSON endpoints.
//!
//! Endpoints mounted:
//! - `GET /healthz`
//! - `POST /product.v1.ConversationService/{Create,List,Get,Update,Delete}Conversation`
//! - `POST /exa.language_server_pb.LanguageServerService/{GetAllPlugins,RefreshMcpServers,GetSidecars,GetSidecarEvents,ListSidecarLogFiles,GetSidecarLogs}`

use crate::{
    backend::{
        CompatBackend, ConversationPatch, CreateConversationParams, ListConversationsParams,
        UpdateConversationParams,
    },
    envelope::{
        EndStreamEnvelope, EnvelopeDecoder, EnvelopeError, FLAG_DATA, HEADER_LEN, encode_data_json,
        encode_end_stream,
    },
    error::{CompatError, ConnectCode, ConnectError, compat_detail},
    proto::{
        CreateConversationRequest, CreateConversationResponse, DeleteConversationRequest,
        DeleteConversationResponse, GetAllPluginsRequest, GetAllPluginsResponse,
        GetConversationRequest, GetSidecarEventsRequest, GetSidecarLogsRequest, GetSidecarsRequest,
        GetSidecarsResponse, HealthResponse, ListConversationsRequest, ListConversationsResponse,
        ListSidecarLogFilesRequest, ListSidecarLogFilesResponse, RefreshMcpServersRequest,
        RefreshMcpServersResponse, UpdateConversationRequest,
    },
    security::{
        CompatConfig, SIDECAR_LOGS_PATH, SecurityConfigError, parse_connect_timeout,
        resolve_model_alias, verify_request,
    },
};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{
        DefaultBodyLimit, Extension, Request, State,
        rejection::{BytesRejection, FailedToBufferBody},
    },
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use serde::{Serialize, de::DeserializeOwned};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

/// Per-request RPC deadline derived from `Connect-Timeout-Ms`.
#[derive(Debug, Clone, Copy)]
struct RpcDeadline(Instant);

const DEFAULT_PAGE_SIZE: u32 = 20;
const MAX_PAGE_SIZE: u32 = 100;
const DEFAULT_EVENTS_LIMIT: u32 = 50;
const MAX_EVENTS_LIMIT: u32 = 500;

#[derive(Clone)]
struct CompatState {
    config: Arc<CompatConfig>,
    backend: Arc<dyn CompatBackend>,
}

/// Builds the Axum router serving the opt-in Antigravity Connect HTTP+JSON API.
///
/// Validates `config` before constructing the router; non-loopback plain HTTP
/// or missing security parameters fail fast here.
pub fn build_router(
    config: CompatConfig,
    backend: Arc<dyn CompatBackend>,
) -> Result<Router, SecurityConfigError> {
    config.validate()?;
    let body_limit = config.max_body_bytes.saturating_add(HEADER_LEN);
    let state = CompatState {
        config: Arc::new(config),
        backend,
    };

    let router = Router::new()
        .route("/healthz", get(healthz))
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(create_conversation),
        )
        .route(
            "/product.v1.ConversationService/ListConversations",
            post(list_conversations),
        )
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(get_conversation),
        )
        .route(
            "/product.v1.ConversationService/UpdateConversation",
            post(update_conversation),
        )
        .route(
            "/product.v1.ConversationService/DeleteConversation",
            post(delete_conversation),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetAllPlugins",
            post(get_all_plugins),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/RefreshMcpServers",
            post(refresh_mcp_servers),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetSidecars",
            post(get_sidecars),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetSidecarEvents",
            post(get_sidecar_events),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/ListSidecarLogFiles",
            post(list_sidecar_log_files),
        )
        .route(SIDECAR_LOGS_PATH, post(get_sidecar_logs))
        .fallback(unimplemented_method)
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_guard_middleware,
        ))
        .with_state(state);

    Ok(router)
}

async fn security_guard_middleware(
    State(state): State<CompatState>,
    mut request: Request,
    next: Next,
) -> Response {
    let received_at = Instant::now();
    let correlation_id = Uuid::new_v4();

    // Parse Connect-Timeout-Ms up front so a valid deadline bounds asynchronous
    // admission (sealed-environment and remote broker session verification) as
    // well as RPC dispatch. Header parse errors are deferred until after
    // admission so unauthenticated, misdirected, or sealed requests keep their
    // security rejection.
    let timeout_parse = parse_connect_timeout(request.headers());
    let deadline = match &timeout_parse {
        Ok(Some(ms)) => received_at.checked_add(Duration::from_millis(*ms)),
        Ok(None) | Err(_) => None,
    };

    let verify_fut = verify_request(
        &state.config,
        state.backend.as_ref(),
        request.method(),
        request.uri(),
        request.version(),
        request.headers(),
    );

    let verify_result = match deadline {
        Some(dl) => match tokio::time::timeout_at(dl, verify_fut).await {
            Ok(res) => res,
            Err(_) => {
                // Deadline expired before admission completed: fail closed
                // without calling the RPC handler and preserve the
                // non-admitted HTTP error transport.
                return CompatError::DeadlineExceeded
                    .into_http_response("connect_timeout", correlation_id);
            }
        },
        None => verify_fut.await,
    };

    if let Err(err) = verify_result {
        return err.into_http_response("security_guard", correlation_id);
    }

    let is_streaming =
        *request.method() == Method::POST && request.uri().path() == SIDECAR_LOGS_PATH;
    let max_frame_bytes = state.config.max_frame_bytes;

    let timeout_ms = match timeout_parse {
        Ok(ms) => ms,
        Err(err) => {
            return if is_streaming {
                stream_error_response(err, "security_guard", correlation_id, max_frame_bytes)
            } else {
                err.into_http_response("security_guard", correlation_id)
            };
        }
    };

    if let Some(ms) = timeout_ms {
        if ms == 0 || deadline.is_some_and(|dl| Instant::now() >= dl) {
            let err = CompatError::DeadlineExceeded;
            return if is_streaming {
                stream_error_response(err, "connect_timeout", correlation_id, max_frame_bytes)
            } else {
                err.into_http_response("connect_timeout", correlation_id)
            };
        }

        if let Some(dl) = deadline {
            request.extensions_mut().insert(RpcDeadline(dl));
            match tokio::time::timeout_at(dl, next.run(request)).await {
                Ok(mut response) => {
                    apply_security_headers(&mut response);
                    return response;
                }
                Err(_) => {
                    let err = CompatError::DeadlineExceeded;
                    return if is_streaming {
                        stream_error_response(
                            err,
                            "connect_timeout",
                            correlation_id,
                            max_frame_bytes,
                        )
                    } else {
                        err.into_http_response("connect_timeout", correlation_id)
                    };
                }
            }
        }
    }

    let mut response = next.run(request).await;
    apply_security_headers(&mut response);
    response
}

fn apply_security_headers(response: &mut Response) {
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert_with(|| HeaderValue::from_static("no-store"));
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("no-referrer"));
}

fn json_ok<T: Serialize>(value: &T, operation: &'static str, correlation_id: Uuid) -> Response {
    match serde_json::to_vec(value) {
        Ok(bytes) => {
            let mut response = (StatusCode::OK, bytes).into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            apply_security_headers(&mut response);
            response
        }
        Err(err) => {
            let error_ref: &dyn std::error::Error = &err;
            tracing::error!(
                operation,
                correlation_id = %correlation_id,
                error = error_ref,
                "failed to serialize compat response"
            );
            ConnectError::new(ConnectCode::Internal, "failed to encode JSON response")
                .into_response()
        }
    }
}

fn decode_json_body<T: DeserializeOwned>(body: &Bytes) -> Result<T, CompatError> {
    if body.is_empty() {
        return serde_json::from_slice(b"{}").map_err(CompatError::InvalidJson);
    }
    serde_json::from_slice(body).map_err(CompatError::InvalidJson)
}

async fn unimplemented_method(request: Request) -> Response {
    let correlation_id = Uuid::new_v4();
    let method = request.uri().path().to_owned();
    CompatError::UnimplementedMethod { method }
        .into_http_response("unimplemented_method", correlation_id)
}

// ---------------------------------------------------------------------------
// GET /healthz
// ---------------------------------------------------------------------------

async fn healthz(State(state): State<CompatState>) -> Response {
    let correlation_id = Uuid::new_v4();
    match state.backend.health().await {
        Ok(status) => json_ok(
            &HealthResponse {
                status: "ok".to_owned(),
                version: status.version,
                gateway_ready: status.gateway_ready,
            },
            "healthz",
            correlation_id,
        ),
        Err(report) => CompatError::Backend(report).into_http_response("healthz", correlation_id),
    }
}

// ---------------------------------------------------------------------------
// product.v1.ConversationService
// ---------------------------------------------------------------------------

async fn create_conversation(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: CreateConversationRequest = decode_json_body(&body)?;
        let model = match req.model_alias {
            Some(alias) => {
                let catalog = state.backend.list_models().await?;
                Some(resolve_model_alias(&alias, &catalog)?)
            }
            None => None,
        };
        let params = CreateConversationParams {
            title: req.title.filter(|t| !t.trim().is_empty()),
            prompt: req.prompt.and_then(|p| p.into_text()),
            workspace_uris: req.workspace_uris,
            model,
            group_id: req.group_id.filter(|g| !g.trim().is_empty()),
            tags: req.tags,
        };
        let created = state.backend.create_conversation(params).await?;
        Ok::<_, CompatError>(CreateConversationResponse {
            conversation_id: created.id,
            state: created.state,
            last_error: created.last_error,
        })
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "create_conversation", correlation_id),
        Err(err) => err.into_http_response("create_conversation", correlation_id),
    }
}

async fn list_conversations(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: ListConversationsRequest = decode_json_body(&body)?;
        let page_size = match req.page_size {
            None | Some(0) => DEFAULT_PAGE_SIZE,
            Some(n) if n < 0 => {
                return Err(CompatError::InvalidRequest {
                    reason: "page_size must be non-negative".to_owned(),
                });
            }
            Some(n) => (n as u32).min(MAX_PAGE_SIZE),
        };
        let params = ListConversationsParams {
            page_size,
            page_token: req.page_token.filter(|t| !t.is_empty()),
            include_archived: req.include_archived,
            starred_only: req.starred_only,
            tag: req.tag.filter(|t| !t.is_empty()),
            group_id: req.group_id.filter(|g| !g.is_empty()),
        };
        let page = state.backend.list_conversations(params).await?;
        Ok::<_, CompatError>(ListConversationsResponse {
            conversations: page.conversations,
            next_page_token: page.next_page_token,
            total_size: page.total_size,
        })
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "list_conversations", correlation_id),
        Err(err) => err.into_http_response("list_conversations", correlation_id),
    }
}

async fn get_conversation(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: GetConversationRequest = decode_json_body(&body)?;
        if req.conversation_id.trim().is_empty() {
            return Err(CompatError::InvalidRequest {
                reason: "conversation_id is required".to_owned(),
            });
        }
        let metadata = state.backend.get_conversation(&req.conversation_id).await?;
        Ok::<_, CompatError>(metadata)
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "get_conversation", correlation_id),
        Err(err) => err.into_http_response("get_conversation", correlation_id),
    }
}

async fn update_conversation(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: UpdateConversationRequest = decode_json_body(&body)?;
        if req.conversation_id.trim().is_empty() {
            return Err(CompatError::InvalidRequest {
                reason: "conversation_id is required".to_owned(),
            });
        }
        let patch = build_conversation_patch(
            req.title,
            req.archived,
            req.starred,
            req.tags,
            req.group_id,
            req.update_mask.map(|mask| mask.into_paths()),
        )?;
        let updated = state
            .backend
            .update_conversation(UpdateConversationParams {
                conversation_id: req.conversation_id,
                patch,
            })
            .await?;
        Ok::<_, CompatError>(updated)
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "update_conversation", correlation_id),
        Err(err) => err.into_http_response("update_conversation", correlation_id),
    }
}

fn build_conversation_patch(
    title: Option<String>,
    archived: Option<bool>,
    starred: Option<bool>,
    tags: Option<Vec<String>>,
    group_id: Option<String>,
    update_mask: Option<Vec<String>>,
) -> Result<ConversationPatch, CompatError> {
    match update_mask {
        None => Ok(ConversationPatch {
            title,
            archived,
            starred,
            tags,
            group_id: group_id.map(|g| (!g.is_empty()).then_some(g)),
        }),
        Some(paths) => {
            if paths.is_empty() {
                return Err(CompatError::InvalidRequest {
                    reason: "update_mask must specify at least one field when provided".to_owned(),
                });
            }
            let mut apply_title = false;
            let mut apply_archived = false;
            let mut apply_starred = false;
            let mut apply_tags = false;
            let mut apply_group_id = false;
            for path in paths {
                match path.as_str() {
                    "title" => apply_title = true,
                    "archived" => apply_archived = true,
                    "starred" => apply_starred = true,
                    "tags" => apply_tags = true,
                    "group_id" | "groupId" | "conversation_group_id" | "conversationGroupId" => {
                        apply_group_id = true;
                    }
                    unknown => {
                        return Err(CompatError::InvalidRequest {
                            reason: format!("unknown update_mask path: {unknown}"),
                        });
                    }
                }
            }
            Ok(ConversationPatch {
                title: apply_title.then(|| title.unwrap_or_default()),
                archived: apply_archived.then(|| archived.unwrap_or(false)),
                starred: apply_starred.then(|| starred.unwrap_or(false)),
                tags: apply_tags.then(|| tags.unwrap_or_default()),
                group_id: apply_group_id.then(|| group_id.filter(|g| !g.is_empty())),
            })
        }
    }
}

async fn delete_conversation(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: DeleteConversationRequest = decode_json_body(&body)?;
        if req.conversation_id.trim().is_empty() {
            return Err(CompatError::InvalidRequest {
                reason: "conversation_id is required".to_owned(),
            });
        }
        state
            .backend
            .delete_conversation(&req.conversation_id)
            .await?;
        Ok::<_, CompatError>(DeleteConversationResponse {})
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "delete_conversation", correlation_id),
        Err(err) => err.into_http_response("delete_conversation", correlation_id),
    }
}

// ---------------------------------------------------------------------------
// exa.language_server_pb.LanguageServerService (read-only inspection)
// ---------------------------------------------------------------------------

async fn get_all_plugins(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: GetAllPluginsRequest = decode_json_body(&body)?;
        let plugins = state.backend.get_all_plugins(&req.workspace_uris).await?;
        Ok::<_, CompatError>(GetAllPluginsResponse { plugins })
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "get_all_plugins", correlation_id),
        Err(err) => err.into_http_response("get_all_plugins", correlation_id),
    }
}

async fn refresh_mcp_servers(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: RefreshMcpServersRequest = decode_json_body(&body)?;
        let server_name = req.server_name.as_deref().filter(|s| !s.trim().is_empty());
        let servers = state.backend.refresh_mcp_servers(server_name).await?;
        Ok::<_, CompatError>(RefreshMcpServersResponse { servers })
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "refresh_mcp_servers", correlation_id),
        Err(err) => err.into_http_response("refresh_mcp_servers", correlation_id),
    }
}

async fn get_sidecars(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let _req: GetSidecarsRequest = decode_json_body(&body)?;
        let sidecars = state.backend.get_sidecars().await?;
        Ok::<_, CompatError>(GetSidecarsResponse { sidecars })
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "get_sidecars", correlation_id),
        Err(err) => err.into_http_response("get_sidecars", correlation_id),
    }
}

async fn get_sidecar_events(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: GetSidecarEventsRequest = decode_json_body(&body)?;
        if req.sidecar_id.trim().is_empty() {
            return Err(CompatError::InvalidRequest {
                reason: "sidecar_id is required".to_owned(),
            });
        }
        let limit = match req.limit {
            None | Some(0) => DEFAULT_EVENTS_LIMIT,
            Some(n) if n < 0 => {
                return Err(CompatError::InvalidRequest {
                    reason: "limit must be non-negative".to_owned(),
                });
            }
            Some(n) => (n as u32).min(MAX_EVENTS_LIMIT),
        };
        let resp = state
            .backend
            .get_sidecar_events(&req.sidecar_id, req.since_cursor, limit)
            .await?;
        Ok::<_, CompatError>(resp)
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "get_sidecar_events", correlation_id),
        Err(err) => err.into_http_response("get_sidecar_events", correlation_id),
    }
}

async fn list_sidecar_log_files(State(state): State<CompatState>, body: Bytes) -> Response {
    let correlation_id = Uuid::new_v4();
    let result = async {
        let req: ListSidecarLogFilesRequest = decode_json_body(&body)?;
        if req.sidecar_id.trim().is_empty() {
            return Err(CompatError::InvalidRequest {
                reason: "sidecar_id is required".to_owned(),
            });
        }
        let files = state
            .backend
            .list_sidecar_log_files(&req.sidecar_id)
            .await?;
        Ok::<_, CompatError>(ListSidecarLogFilesResponse { files })
    }
    .await;

    match result {
        Ok(resp) => json_ok(&resp, "list_sidecar_log_files", correlation_id),
        Err(err) => err.into_http_response("list_sidecar_log_files", correlation_id),
    }
}

async fn get_sidecar_logs(
    State(state): State<CompatState>,
    rpc_deadline: Option<Extension<RpcDeadline>>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let correlation_id = Uuid::new_v4();
    let max_frame_bytes = state.config.max_frame_bytes;
    let deadline = rpc_deadline.map(|Extension(d)| d.0);

    let body = match body {
        Ok(body) => body,
        Err(rejection) => {
            let err = match &rejection {
                BytesRejection::FailedToBufferBody(FailedToBufferBody::LengthLimitError(_)) => {
                    CompatError::RequestBodyTooLarge {
                        max_bytes: state.config.max_body_bytes.saturating_add(HEADER_LEN),
                        source: rejection,
                    }
                }
                _ => CompatError::RequestBodyRead(rejection),
            };
            return stream_error_response(err, "get_sidecar_logs", correlation_id, max_frame_bytes);
        }
    };

    let req = match decode_streaming_request(&body, max_frame_bytes) {
        Ok(req) => req,
        Err(err) => {
            return stream_error_response(err, "get_sidecar_logs", correlation_id, max_frame_bytes);
        }
    };

    if req.sidecar_id.trim().is_empty() {
        return stream_error_response(
            CompatError::InvalidRequest {
                reason: "sidecar_id is required".to_owned(),
            },
            "get_sidecar_logs",
            correlation_id,
            max_frame_bytes,
        );
    }

    match state.backend.stream_sidecar_logs(req).await {
        Err(report) => stream_error_response(
            CompatError::Backend(report),
            "get_sidecar_logs",
            correlation_id,
            max_frame_bytes,
        ),
        Ok(stream) => {
            let byte_stream = futures_util::stream::unfold(
                StreamState::Running {
                    stream,
                    max_frame_bytes,
                    correlation_id,
                    deadline,
                },
                |state| async move {
                    match state {
                        StreamState::Done => None,
                        StreamState::Running {
                            mut stream,
                            max_frame_bytes,
                            correlation_id,
                            deadline,
                        } => {
                            let next_item = match deadline {
                                Some(dl) => {
                                    if Instant::now() >= dl {
                                        let (connect_err, _) = CompatError::DeadlineExceeded
                                            .into_connect_error("get_sidecar_logs", correlation_id);
                                        let frame =
                                            encode_error_trailer(connect_err, max_frame_bytes);
                                        return Some((
                                            Ok::<Bytes, Infallible>(Bytes::from(frame)),
                                            StreamState::Done,
                                        ));
                                    }
                                    match tokio::time::timeout_at(dl, stream.next()).await {
                                        Ok(item) => item,
                                        Err(_) => {
                                            let (connect_err, _) = CompatError::DeadlineExceeded
                                                .into_connect_error(
                                                    "get_sidecar_logs",
                                                    correlation_id,
                                                );
                                            let frame =
                                                encode_error_trailer(connect_err, max_frame_bytes);
                                            return Some((
                                                Ok::<Bytes, Infallible>(Bytes::from(frame)),
                                                StreamState::Done,
                                            ));
                                        }
                                    }
                                }
                                None => stream.next().await,
                            };

                            match next_item {
                                Some(Ok(chunk)) => {
                                    match encode_data_json(&chunk, max_frame_bytes) {
                                        Ok(bytes) => Some((
                                            Ok::<Bytes, Infallible>(Bytes::from(bytes)),
                                            StreamState::Running {
                                                stream,
                                                max_frame_bytes,
                                                correlation_id,
                                                deadline,
                                            },
                                        )),
                                        Err(err) => {
                                            let error_ref: &dyn std::error::Error = &err;
                                            tracing::warn!(
                                                operation = "get_sidecar_logs",
                                                correlation_id = %correlation_id,
                                                error = error_ref,
                                                "sidecar log chunk exceeded max frame size"
                                            );
                                            let connect_err = ConnectError::new(
                                                err.connect_code(),
                                                err.to_string(),
                                            )
                                            .with_detail(compat_detail(
                                                "Protocol",
                                                correlation_id,
                                                Vec::new(),
                                            ));
                                            let frame =
                                                encode_error_trailer(connect_err, max_frame_bytes);
                                            Some((
                                                Ok::<Bytes, Infallible>(Bytes::from(frame)),
                                                StreamState::Done,
                                            ))
                                        }
                                    }
                                }
                                Some(Err(report)) => {
                                    let (connect_err, _) = CompatError::Backend(report)
                                        .into_connect_error("get_sidecar_logs", correlation_id);
                                    let frame = encode_error_trailer(connect_err, max_frame_bytes);
                                    Some((
                                        Ok::<Bytes, Infallible>(Bytes::from(frame)),
                                        StreamState::Done,
                                    ))
                                }
                                None => {
                                    let frame = encode_end_stream(
                                        &EndStreamEnvelope::ok(),
                                        max_frame_bytes,
                                    )
                                    .unwrap_or_else(|_| fallback_ok_frame());
                                    Some((
                                        Ok::<Bytes, Infallible>(Bytes::from(frame)),
                                        StreamState::Done,
                                    ))
                                }
                            }
                        }
                    }
                },
            );
            connect_stream_response(Body::from_stream(byte_stream))
        }
    }
}

enum StreamState {
    Running {
        stream: crate::backend::LogChunkStream,
        max_frame_bytes: usize,
        correlation_id: Uuid,
        deadline: Option<Instant>,
    },
    Done,
}

fn stream_error_response(
    err: CompatError,
    operation: &'static str,
    correlation_id: Uuid,
    max_frame_bytes: usize,
) -> Response {
    let (connect_err, _) = err.into_connect_error(operation, correlation_id);
    let frame = encode_error_trailer(connect_err, max_frame_bytes);
    connect_stream_response(Body::from(frame))
}

fn encode_error_trailer(connect_err: ConnectError, max_frame_bytes: usize) -> Vec<u8> {
    if let Ok(frame) = encode_end_stream(
        &EndStreamEnvelope::error(connect_err.clone()),
        max_frame_bytes,
    ) {
        return frame;
    }

    // If the optional JSON `debug` mirror pushed the trailer over `max_frame_bytes`,
    // strip `debug` while preserving `code`, `message`, `type`, and binary protobuf `value`.
    let mut without_debug = connect_err.clone();
    for detail in &mut without_debug.details {
        detail.debug = None;
    }
    if let Ok(frame) = encode_end_stream(&EndStreamEnvelope::error(without_debug), max_frame_bytes)
    {
        return frame;
    }

    // Preserve code and message even when details cannot fit within a tiny frame limit.
    let without_details = ConnectError {
        code: connect_err.code,
        message: connect_err.message,
        details: Vec::new(),
    };
    if let Ok(frame) =
        encode_end_stream(&EndStreamEnvelope::error(without_details), max_frame_bytes)
    {
        return frame;
    }

    // Preserve at least the canonical Connect error code if the message itself is oversized.
    let code_only = ConnectError {
        code: connect_err.code,
        message: String::new(),
        details: Vec::new(),
    };
    encode_end_stream(&EndStreamEnvelope::error(code_only), max_frame_bytes)
        .unwrap_or_else(|_| fallback_error_frame())
}

fn decode_streaming_request(
    body: &Bytes,
    max_frame_bytes: usize,
) -> Result<GetSidecarLogsRequest, CompatError> {
    let mut decoder = EnvelopeDecoder::new(max_frame_bytes);
    let mut frames = decoder.feed(body)?;
    decoder.finish()?;
    if frames.len() != 1 {
        return Err(CompatError::InvalidRequest {
            reason: format!(
                "expected exactly one Connect envelope frame in request, got {}",
                frames.len()
            ),
        });
    }
    let frame = frames.remove(0);
    if frame.flags != FLAG_DATA {
        return Err(CompatError::Envelope(EnvelopeError::UnexpectedFrameFlags {
            flags: frame.flags,
        }));
    }
    let req: GetSidecarLogsRequest = frame.decode_json()?;
    Ok(req)
}

fn connect_stream_response(body: Body) -> Response {
    let mut response = (StatusCode::OK, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/connect+json"),
    );
    apply_security_headers(&mut response);
    response
}

fn fallback_ok_frame() -> Vec<u8> {
    let payload = b"{}";
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.push(crate::envelope::FLAG_END_STREAM);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn fallback_error_frame() -> Vec<u8> {
    let payload = br#"{"error":{"code":"internal","message":"failed to encode error trailer"}}"#;
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.push(crate::envelope::FLAG_END_STREAM);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}
