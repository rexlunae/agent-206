//! Typed HTTP client for Joshua's local/tunneled management API.
//!
//! Speaks Joshua's `/v1/models`, `/status`, `/v1/models/load`, and `/v1/models/unload`
//! endpoints. Never hardcodes model names or limits.

use a206_core::ErrorKind;
use serde::{Deserialize, Serialize};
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
}

impl crate::error::Classified for JoshuaApiError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Client(_) => ErrorKind::Internal,
            Self::Request(_) => ErrorKind::Unavailable,
            Self::HttpStatus { status, .. } if *status == 400 || *status == 404 => {
                ErrorKind::InvalidRequest
            }
            Self::HttpStatus { status, .. } if *status == 409 => ErrorKind::Conflict,
            Self::HttpStatus { .. } | Self::Decode(_) => ErrorKind::Provider,
        })
    }
}

pub type Result<T, E = JoshuaApiError> = std::result::Result<T, E>;

/// Summary of one model returned by `GET /v1/models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiModelEntry {
    pub id: String,
    pub context_length: Option<u32>,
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

/// Client targeting one Joshua HTTP endpoint (`http://127.0.0.1:<port>`).
#[derive(Clone)]
pub struct JoshuaClient {
    base_url: String,
    probe_http: reqwest::Client,
    load_http: reqwest::Client,
}

impl JoshuaClient {
    pub fn new(base_url: impl Into<String>) -> Result<Self> {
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
            base_url,
            probe_http,
            load_http,
        })
    }

    /// Fetch available/loaded models from `GET /v1/models`.
    pub async fn list_models(&self) -> Result<Vec<ApiModelEntry>> {
        let url = format!("{}/v1/models", self.base_url);
        let resp = self
            .probe_http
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
        let body: ModelsListResponse = resp.json().await.map_err(JoshuaApiError::Decode)?;
        Ok(body
            .data
            .into_iter()
            .map(|entry| ApiModelEntry {
                id: entry.id,
                context_length: entry.context_length.or(entry.max_model_len),
            })
            .collect())
    }

    /// Fetch live server status and loaded-model telemetry from `GET /status`.
    pub async fn status(&self) -> Result<ServerStatus> {
        let url = format!("{}/status", self.base_url);
        let resp = self
            .probe_http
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
        let body: RawStatusResponse = resp.json().await.map_err(JoshuaApiError::Decode)?;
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
        let url = format!("{}/v1/models/load", self.base_url);
        let payload = LoadModelBody {
            model: model.to_owned(),
            n_ctx,
        };
        let resp = self
            .load_http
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

    /// Ask Joshua to unload a model via `POST /v1/models/unload`.
    pub async fn unload_model(&self, id: &str) -> Result<()> {
        let url = format!("{}/v1/models/unload", self.base_url);
        let payload = UnloadModelBody { id: id.to_owned() };
        let resp = self
            .probe_http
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

        let app = Router::new()
            .route(
                "/v1/models",
                get(move || {
                    let id = model_for_list.clone();
                    async move { Json(json!({ "data": [{ "id": id, "context_length": 8192 }] })) }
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
                    async move {
                        let id = body["model"].as_str().unwrap_or_default().to_owned();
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

        assert!(client.status().await.unwrap().models.is_empty());

        client.load_model(&model_id, Some(4096)).await.unwrap();
        let st = client.status().await.unwrap();
        assert_eq!(st.version.as_deref(), Some("0.9.0-test"));
        assert_eq!(st.models.len(), 1);
        assert_eq!(st.models[0].id, model_id);
        assert_eq!(st.models[0].backend.as_deref(), Some("cpu"));

        client.unload_model(&model_id).await.unwrap();
        assert!(client.status().await.unwrap().models.is_empty());
    }
}
