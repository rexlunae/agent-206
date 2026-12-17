//! Typed HTTP client for Joshua's local/tunneled management API.
//!
//! Speaks Joshua's `/v1/models`, `/status`, `/v1/models/load`, and `/v1/models/unload`
//! endpoints. Never hardcodes model names or limits.

use a206_core::{BrokerPairing, ErrorKind, Id, ProviderApi, ProviderConfig};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const LOAD_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, thiserror::Error)]
pub enum JoshuaApiError {
    #[error("could not build HTTP client for Joshua")]
    Client(#[source] reqwest::Error),
    #[error("Joshua API request failed")]
    Request(#[source] reqwest::Error),
    #[error("Joshua API returned HTTP {status}: {detail}")]
    HttpStatus { status: u16, detail: String },
    #[error("could not decode Joshua API response")]
    Decode(#[source] reqwest::Error),
    #[error("could not decode Joshua API JSON payload")]
    DecodeJson(#[source] serde_json::Error),
    #[error("invalid Joshua API URL")]
    Url(#[source] url::ParseError),
    #[error("vault-brokered Joshua request failed")]
    Broker(#[from] crate::provider::ProviderError),
    #[cfg(unix)]
    #[error("embedded Joshua request failed")]
    Embedded(#[from] a206_joshua::EmbeddedDispatchError),
    #[cfg(unix)]
    #[error("could not build embedded Joshua request")]
    EmbeddedRequest(#[source] axum::http::Error),
    #[cfg(unix)]
    #[error("could not read embedded Joshua response body")]
    EmbeddedBody(#[source] axum::Error),
}

impl crate::error::Classified for JoshuaApiError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Client(_) | Self::Url(_) => ErrorKind::Internal,
            #[cfg(unix)]
            Self::EmbeddedRequest(_) => ErrorKind::Internal,
            Self::Request(_) => ErrorKind::Unavailable,
            #[cfg(unix)]
            Self::Embedded(_) => ErrorKind::Unavailable,
            Self::HttpStatus { status, .. } if *status == 400 || *status == 404 => {
                ErrorKind::InvalidRequest
            }
            Self::HttpStatus { status, .. } if *status == 401 || *status == 403 => {
                ErrorKind::PermissionDenied
            }
            Self::HttpStatus { status, .. } if *status == 409 => ErrorKind::Conflict,
            Self::HttpStatus { .. } | Self::Decode(_) | Self::DecodeJson(_) => ErrorKind::Provider,
            #[cfg(unix)]
            Self::EmbeddedBody(_) => ErrorKind::Provider,
            Self::Broker(err) => return crate::error::classify(err),
        })
    }
}

pub type Result<T, E = JoshuaApiError> = std::result::Result<T, E>;

/// Summary of one model returned by `GET /v1/models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiModelEntry {
    pub id: String,
    pub context_length: Option<u32>,
    /// The context the model was trained with (`max_context_length`).
    pub max_context_length: Option<u32>,
}

/// Summary of one loaded model returned by `GET /status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLoadedModel {
    pub id: String,
    pub n_ctx: Option<u32>,
    pub backend: Option<String>,
    pub in_flight: Option<u32>,
    pub max_concurrency: Option<u32>,
}

/// Server status snapshot returned by `GET /status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub version: Option<String>,
    pub models: Vec<StatusLoadedModel>,
}

/// Optional vault-brokered authentication context for a token-protected Joshua server.
#[derive(Clone)]
pub struct JoshuaBrokerAuth {
    pub credential: String,
    pub root: PathBuf,
    pub pairing: Option<BrokerPairing>,
}

#[derive(Clone)]
enum Transport {
    Http {
        base_url: String,
        probe_http: reqwest::Client,
        load_http: reqwest::Client,
        auth: Option<JoshuaBrokerAuth>,
    },
    #[cfg(unix)]
    Embedded(a206_joshua::EmbeddedHandle),
}

/// Client targeting one Joshua HTTP endpoint (`http://127.0.0.1:<port>`) or an
/// in-process embedded Joshua router.
#[derive(Clone)]
pub struct JoshuaClient {
    transport: Transport,
}

impl JoshuaClient {
    pub fn new(base_url: impl Into<String>) -> Result<Self> {
        Self::with_auth(base_url, None)
    }

    pub fn with_auth(base_url: impl Into<String>, auth: Option<JoshuaBrokerAuth>) -> Result<Self> {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let probe_http = reqwest::Client::builder()
            .timeout(PROBE_TIMEOUT)
            .build()
            .map_err(JoshuaApiError::Client)?;
        let load_http = reqwest::Client::builder()
            .timeout(LOAD_TIMEOUT)
            .build()
            .map_err(JoshuaApiError::Client)?;
        Ok(Self {
            transport: Transport::Http {
                base_url,
                probe_http,
                load_http,
                auth,
            },
        })
    }

    /// Construct a zero-network client backed by an in-process embedded Joshua router.
    #[cfg(unix)]
    pub fn embedded(handle: a206_joshua::EmbeddedHandle) -> Self {
        Self {
            transport: Transport::Embedded(handle),
        }
    }

    #[cfg(unix)]
    async fn embedded_json(
        handle: &a206_joshua::EmbeddedHandle,
        method: axum::http::Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let mut builder = axum::http::Request::builder().method(method).uri(path);
        let req_body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                let bytes = serde_json::to_vec(value).map_err(JoshuaApiError::DecodeJson)?;
                axum::body::Body::from(bytes)
            }
            None => axum::body::Body::empty(),
        };
        let request = builder
            .body(req_body)
            .map_err(JoshuaApiError::EmbeddedRequest)?;
        let response = handle.call(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .map_err(JoshuaApiError::EmbeddedBody)?;
        if !status.is_success() {
            let detail = String::from_utf8_lossy(&bytes);
            return Err(JoshuaApiError::HttpStatus {
                status: status.as_u16(),
                detail: truncate_detail(&detail),
            });
        }
        serde_json::from_slice(&bytes).map_err(JoshuaApiError::DecodeJson)
    }

    async fn brokered_json(
        base_url: &str,
        auth: &JoshuaBrokerAuth,
        method: reqwest::Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let url = url::Url::parse(&format!("{base_url}{path}")).map_err(JoshuaApiError::Url)?;
        let config = ProviderConfig {
            id: Id::nil(),
            label: "Joshua".to_owned(),
            base_url: format!("{base_url}/v1"),
            credential: Some(auth.credential.clone()),
            api: ProviderApi::OpenAi,
            shared: false,
        };
        let broker = crate::provider::Broker {
            root: &auth.root,
            pairing: auth.pairing.as_ref(),
        };
        crate::provider::request_json(&config, broker, method, url, body)
            .await
            .map_err(JoshuaApiError::Broker)
    }

    /// Fetch available/loaded models from `GET /v1/models`.
    pub async fn list_models(&self) -> Result<Vec<ApiModelEntry>> {
        let body: ModelsListResponse = match &self.transport {
            #[cfg(unix)]
            Transport::Embedded(handle) => {
                let value =
                    Self::embedded_json(handle, axum::http::Method::GET, "/v1/models", None)
                        .await?;
                serde_json::from_value(value).map_err(JoshuaApiError::DecodeJson)?
            }
            Transport::Http {
                base_url,
                probe_http,
                auth,
                ..
            } => {
                if let Some(auth) = auth {
                    let value = Self::brokered_json(
                        base_url,
                        auth,
                        reqwest::Method::GET,
                        "/v1/models",
                        None,
                    )
                    .await?;
                    serde_json::from_value(value).map_err(JoshuaApiError::DecodeJson)?
                } else {
                    let url = format!("{base_url}/v1/models");
                    let resp = probe_http
                        .get(&url)
                        .send()
                        .await
                        .map_err(JoshuaApiError::Request)?;
                    let status = resp.status();
                    if !status.is_success() {
                        let body = resp.text().await.unwrap_or_default();
                        return Err(JoshuaApiError::HttpStatus {
                            status: status.as_u16(),
                            detail: truncate_detail(&body),
                        });
                    }
                    resp.json().await.map_err(JoshuaApiError::Decode)?
                }
            }
        };
        Ok(body
            .data
            .into_iter()
            .map(|entry| ApiModelEntry {
                id: entry.id,
                context_length: entry.context_length.or(entry.max_model_len),
                max_context_length: entry.max_context_length,
            })
            .collect())
    }

    /// Fetch live server status and loaded-model telemetry from `GET /status`.
    pub async fn status(&self) -> Result<ServerStatus> {
        let body: RawStatusResponse = match &self.transport {
            #[cfg(unix)]
            Transport::Embedded(handle) => {
                let value =
                    Self::embedded_json(handle, axum::http::Method::GET, "/status", None).await?;
                serde_json::from_value(value).map_err(JoshuaApiError::DecodeJson)?
            }
            Transport::Http {
                base_url,
                probe_http,
                auth,
                ..
            } => {
                if let Some(auth) = auth {
                    let value =
                        Self::brokered_json(base_url, auth, reqwest::Method::GET, "/status", None)
                            .await?;
                    serde_json::from_value(value).map_err(JoshuaApiError::DecodeJson)?
                } else {
                    let url = format!("{base_url}/status");
                    let resp = probe_http
                        .get(&url)
                        .send()
                        .await
                        .map_err(JoshuaApiError::Request)?;
                    let status = resp.status();
                    if !status.is_success() {
                        let body = resp.text().await.unwrap_or_default();
                        return Err(JoshuaApiError::HttpStatus {
                            status: status.as_u16(),
                            detail: truncate_detail(&body),
                        });
                    }
                    resp.json().await.map_err(JoshuaApiError::Decode)?
                }
            }
        };
        Ok(ServerStatus {
            version: body.version,
            models: body
                .models
                .into_iter()
                .map(|m| StatusLoadedModel {
                    id: m.id,
                    n_ctx: m.n_ctx,
                    backend: m.backend,
                    in_flight: m.in_flight,
                    max_concurrency: m.max_concurrency,
                })
                .collect(),
        })
    }

    /// Ask Joshua to load a model from `--model-dir` via `POST /v1/models/load`.
    pub async fn load_model(&self, model: &str, n_ctx: Option<u32>) -> Result<()> {
        let payload = LoadModelBody {
            model: model.to_owned(),
            n_ctx,
        };
        match &self.transport {
            #[cfg(unix)]
            Transport::Embedded(handle) => {
                let body = serde_json::to_value(&payload).map_err(JoshuaApiError::DecodeJson)?;
                let _ = Self::embedded_json(
                    handle,
                    axum::http::Method::POST,
                    "/v1/models/load",
                    Some(&body),
                )
                .await?;
                Ok(())
            }
            Transport::Http {
                base_url,
                load_http,
                auth,
                ..
            } => {
                if let Some(auth) = auth {
                    let body =
                        serde_json::to_value(&payload).map_err(JoshuaApiError::DecodeJson)?;
                    let _ = Self::brokered_json(
                        base_url,
                        auth,
                        reqwest::Method::POST,
                        "/v1/models/load",
                        Some(&body),
                    )
                    .await?;
                    return Ok(());
                }
                let url = format!("{base_url}/v1/models/load");
                let resp = load_http
                    .post(&url)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(JoshuaApiError::Request)?;
                let status = resp.status();
                if !status.is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(JoshuaApiError::HttpStatus {
                        status: status.as_u16(),
                        detail: truncate_detail(&body),
                    });
                }
                Ok(())
            }
        }
    }

    /// Ask Joshua to unload a model via `POST /v1/models/unload`.
    pub async fn unload_model(&self, id: &str) -> Result<()> {
        let payload = UnloadModelBody { id: id.to_owned() };
        match &self.transport {
            #[cfg(unix)]
            Transport::Embedded(handle) => {
                let body = serde_json::to_value(&payload).map_err(JoshuaApiError::DecodeJson)?;
                let _ = Self::embedded_json(
                    handle,
                    axum::http::Method::POST,
                    "/v1/models/unload",
                    Some(&body),
                )
                .await?;
                Ok(())
            }
            Transport::Http {
                base_url,
                probe_http,
                auth,
                ..
            } => {
                if let Some(auth) = auth {
                    let body =
                        serde_json::to_value(&payload).map_err(JoshuaApiError::DecodeJson)?;
                    let _ = Self::brokered_json(
                        base_url,
                        auth,
                        reqwest::Method::POST,
                        "/v1/models/unload",
                        Some(&body),
                    )
                    .await?;
                    return Ok(());
                }
                let url = format!("{base_url}/v1/models/unload");
                let resp = probe_http
                    .post(&url)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(JoshuaApiError::Request)?;
                let status = resp.status();
                if !status.is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(JoshuaApiError::HttpStatus {
                        status: status.as_u16(),
                        detail: truncate_detail(&body),
                    });
                }
                Ok(())
            }
        }
    }
}

fn truncate_detail(body: &str) -> String {
    let trimmed = body.trim();
    const LIMIT: usize = 240;
    if trimmed.len() <= LIMIT {
        trimmed.to_owned()
    } else {
        let end = trimmed.floor_char_boundary(LIMIT);
        format!("{}…", &trimmed[..end])
    }
}

#[derive(Deserialize)]
struct ModelsListResponse {
    #[serde(default)]
    data: Vec<RawModelEntry>,
}

#[derive(Deserialize)]
struct RawModelEntry {
    id: String,
    #[serde(default)]
    context_length: Option<u32>,
    #[serde(default)]
    max_context_length: Option<u32>,
    #[serde(default)]
    max_model_len: Option<u32>,
}

#[derive(Deserialize)]
struct RawStatusResponse {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    models: Vec<RawStatusModel>,
}

#[derive(Deserialize)]
struct RawStatusModel {
    id: String,
    #[serde(default)]
    n_ctx: Option<u32>,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    in_flight: Option<u32>,
    #[serde(default)]
    max_concurrency: Option<u32>,
}

#[derive(Serialize)]
struct LoadModelBody {
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    n_ctx: Option<u32>,
}

#[derive(Serialize)]
struct UnloadModelBody {
    id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::StatusCode,
        routing::{get, post},
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use uuid::Uuid;

    async fn spawn_mock_joshua(app: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            drop(axum::serve(listener, app).await);
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn client_reads_models_status_and_loads_unloads() {
        let model_id = format!("m-{}", Uuid::new_v4().simple());
        let loaded = Arc::new(Mutex::new(Vec::<String>::new()));

        let model_for_list = model_id.clone();
        let loaded_for_status = loaded.clone();
        let loaded_for_load = loaded.clone();
        let loaded_for_unload = loaded.clone();
        let requests = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let requests_for_load = requests.clone();

        let app = Router::new()
            .route(
                "/v1/models",
                get(move || {
                    let id = model_for_list.clone();
                    async move {
                        Json(json!({ "data": [{
                            "id": id,
                            "context_length": 8192,
                            "max_context_length": 40960
                        }] }))
                    }
                }),
            )
            .route(
                "/status",
                get(move || {
                    let ids = loaded_for_status.lock().unwrap().clone();
                    async move {
                        let models: Vec<_> = ids
                            .into_iter()
                            .map(|id| {
                                json!({
                                    "id": id,
                                    "n_ctx": 8192,
                                    "backend": "cpu",
                                    "in_flight": 1,
                                    "max_concurrency": 4
                                })
                            })
                            .collect();
                        Json(json!({ "version": "0.9.0-test", "models": models }))
                    }
                }),
            )
            .route(
                "/v1/models/load",
                post(move |Json(body): Json<serde_json::Value>| {
                    let loaded = loaded_for_load.clone();
                    let requests = requests_for_load.clone();
                    async move {
                        let id = body["model"].as_str().unwrap_or_default().to_owned();
                        requests.lock().unwrap().push(body);
                        loaded.lock().unwrap().push(id);
                        (StatusCode::OK, Json(json!({ "ok": true })))
                    }
                }),
            )
            .route(
                "/v1/models/unload",
                post(move |Json(body): Json<serde_json::Value>| {
                    let loaded = loaded_for_unload.clone();
                    async move {
                        let id = body["id"].as_str().unwrap_or_default();
                        loaded.lock().unwrap().retain(|m| m != id);
                        (StatusCode::OK, Json(json!({ "ok": true })))
                    }
                }),
            );

        let url = spawn_mock_joshua(app).await;
        let client = JoshuaClient::new(&url).unwrap();

        let models = client.list_models().await.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, model_id);
        assert_eq!(models[0].context_length, Some(8192));
        assert_eq!(models[0].max_context_length, Some(40960));

        assert!(client.status().await.unwrap().models.is_empty());

        client.load_model(&model_id, Some(4096)).await.unwrap();
        assert_eq!(requests.lock().unwrap()[0]["n_ctx"], json!(4096));
        let st = client.status().await.unwrap();
        assert_eq!(st.version.as_deref(), Some("0.9.0-test"));
        assert_eq!(st.models.len(), 1);
        assert_eq!(st.models[0].id, model_id);
        assert_eq!(st.models[0].backend.as_deref(), Some("cpu"));

        client.unload_model(&model_id).await.unwrap();
        assert!(client.status().await.unwrap().models.is_empty());
    }
}
