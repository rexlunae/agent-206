//! OpenFace distributed model archive catalog client (`https://us.mirror.openface.co`).
//!
//! Fetches regional mirror lists, searches mirrored GGUF repositories, reads
//! per-file SHA-256 manifests, and downloads `.torrent` metadata for peer-to-peer
//! transfers via [`crate::torrent::TorrentManager`].
use crate::hub::{is_sha256_hex, parse_quantization, valid_file_path, valid_repo_id};
use crate::network::{DownloadError, Internet, public_request};
use a206_core::{ErrorKind, HubGgufFile, HubModelSummary, ModelSource, OpenFaceMirror};
use futures_util::StreamExt;
use serde::Deserialize;
use std::path::Path;
use url::Url;

/// Default OpenFace HTTPS catalog mirror (US Chicago).
pub const DEFAULT_OPENFACE_ORIGIN: &str = "https://us.mirror.openface.co";
#[cfg(test)]
const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const MAX_LIMIT: u16 = 50;
/// Maximum JSON catalog response accepted from an OpenFace mirror (4 MiB).
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
/// Maximum `.torrent` metadata payload accepted from a mirror (16 MiB).
const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;
const TOKENIZER_PATHS: [&str; 2] = ["tokenizer-compat/tokenizer.json", "tokenizer.json"];

#[derive(Debug, thiserror::Error)]
pub enum OpenFaceError {
    #[error("enter a search query")]
    EmptyQuery,
    #[error("'{repo}' is not a valid OpenFace repository id (expected namespace/name)")]
    InvalidRepoId { repo: String },
    #[error("invalid OpenFace mirror URL")]
    InvalidOrigin(#[source] url::ParseError),
    #[error("OpenFace mirror must be a credential-free public HTTPS URL")]
    InsecureMirror,
    #[error("could not build HTTP client for OpenFace")]
    Client(#[source] reqwest::Error),
    #[error("OpenFace network policy rejected or failed the request")]
    Network(#[source] DownloadError),
    #[error("OpenFace request failed")]
    Request(#[source] reqwest::Error),
    #[error("OpenFace returned HTTP {status}")]
    HttpStatus { status: u16 },
    #[error("could not decode OpenFace response")]
    Decode(#[source] serde_json::Error),
    #[error("OpenFace response exceeds the {limit} byte limit")]
    PayloadTooLarge { limit: usize },
    #[error("OpenFace repository '{repo}' does not publish a torrent file")]
    MissingTorrent { repo: String },
}

impl crate::error::Classified for OpenFaceError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::EmptyQuery
            | Self::InvalidRepoId { .. }
            | Self::InvalidOrigin(_)
            | Self::InsecureMirror => ErrorKind::InvalidRequest,
            Self::Client(_) => ErrorKind::Internal,
            Self::Network(err) => return err.kind(),
            Self::MissingTorrent { .. } => ErrorKind::NotFound,
            Self::Request(_)
            | Self::HttpStatus { .. }
            | Self::Decode(_)
            | Self::PayloadTooLarge { .. } => ErrorKind::Provider,
        })
    }
}

pub type Result<T, E = OpenFaceError> = std::result::Result<T, E>;

/// A file entry inside an OpenFace manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFaceFile {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: Option<String>,
}

/// Resolved OpenFace repository metadata ready for UI listing or P2P download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFaceRepo {
    pub repo_id: String,
    pub revision: String,
    pub gguf_files: Vec<HubGgufFile>,
    pub tokenizer_file: Option<OpenFaceFile>,
    pub torrent_url: String,
    pub magnet_uri: Option<String>,
    pub seeders: u64,
    pub total_size_bytes: u64,
}

/// Client for an OpenFace HTTPS catalog mirror.
#[derive(Clone)]
pub struct OpenFaceClient {
    origin: Url,
    #[cfg(test)]
    local_http: Option<reqwest::Client>,
}

impl OpenFaceClient {
    /// Construct a client targeting the default US mirror (`https://us.mirror.openface.co`).
    pub fn default_mirror() -> Result<Self> {
        Self::for_mirror(None)
    }

    /// Construct a client targeting an optional user-selected mirror URL.
    /// Rejects non-HTTPS, credentialed, or private/local mirror URLs.
    pub fn for_mirror(mirror: Option<&str>) -> Result<Self> {
        let raw = mirror
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OPENFACE_ORIGIN);
        let origin = Url::parse(raw).map_err(OpenFaceError::InvalidOrigin)?;
        if !is_safe_mirror_url(&origin) {
            return Err(OpenFaceError::InsecureMirror);
        }
        Ok(Self {
            origin,
            #[cfg(test)]
            local_http: None,
        })
    }

    /// Construct a client targeting an arbitrary origin (for offline tests).
    #[cfg(test)]
    pub fn with_origin(origin: &str) -> Result<Self> {
        let origin = Url::parse(origin).map_err(OpenFaceError::InvalidOrigin)?;
        let http = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("agent-206")
            .build()
            .map_err(OpenFaceError::Client)?;
        Ok(Self {
            origin,
            local_http: Some(http),
        })
    }

    async fn send_get(&self, url: &Url) -> Result<reqwest::Response> {
        #[cfg(test)]
        if let Some(http) = &self.local_http {
            return http
                .get(url.clone())
                .send()
                .await
                .map_err(|e| OpenFaceError::Request(e.without_url()));
        }
        let (resp, _) = public_request(url.as_str(), |_| true, &Internet)
            .await
            .map_err(OpenFaceError::Network)?;
        Ok(resp)
    }

    pub fn origin_str(&self) -> String {
        self.origin.origin().ascii_serialization()
    }

    /// Fetch the list of public HTTPS OpenFace mirrors from `/api/v1/mirrors`.
    pub async fn list_mirrors(&self) -> Result<Vec<OpenFaceMirror>> {
        let url = self
            .origin
            .join("api/v1/mirrors")
            .map_err(OpenFaceError::InvalidOrigin)?;
        let resp = self.send_get(&url).await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(OpenFaceError::HttpStatus {
                status: status.as_u16(),
            });
        }
        let bytes = read_bounded_bytes(resp, MAX_JSON_BYTES).await?;
        let parsed: MirrorsResponse =
            serde_json::from_slice(&bytes).map_err(OpenFaceError::Decode)?;
        let mut mirrors: Vec<OpenFaceMirror> = parsed
            .items
            .into_iter()
            .filter(|item| item.network.eq_ignore_ascii_case("https"))
            .filter(|item| Url::parse(&item.url).is_ok_and(|u| is_safe_mirror_url(&u)))
            .map(|item| OpenFaceMirror {
                id: item.id,
                name: item.name,
                region: item.region,
                url: item.url.trim_end_matches('/').to_owned(),
                primary: item.primary,
            })
            .collect();
        // Put the default US mirror first if present so users see a stable default.
        mirrors.sort_by_key(|m| {
            (
                !m.url.eq_ignore_ascii_case(DEFAULT_OPENFACE_ORIGIN),
                !m.primary,
                m.name.clone(),
            )
        });
        Ok(mirrors)
    }

    /// Search OpenFace mirrored model repositories containing GGUF weights.
    pub async fn search_gguf_models(
        &self,
        query: &str,
        limit: u16,
    ) -> Result<Vec<HubModelSummary>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(OpenFaceError::EmptyQuery);
        }
        let limit = limit.clamp(1, MAX_LIMIT);
        // Fetch extra items before filtering to GGUF repositories because
        // OpenFace indexes safetensors and GGUF repos together.
        let fetch_limit = limit.saturating_mul(3).min(MAX_LIMIT);
        let mut url = self
            .origin
            .join("api/v1/repos")
            .map_err(OpenFaceError::InvalidOrigin)?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("q", query);
            pairs.append_pair("type", "model");
            pairs.append_pair("limit", &fetch_limit.to_string());
        }
        let resp = self.send_get(&url).await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(OpenFaceError::HttpStatus {
                status: status.as_u16(),
            });
        }
        let bytes = read_bounded_bytes(resp, MAX_JSON_BYTES).await?;
        let parsed: ReposResponse =
            serde_json::from_slice(&bytes).map_err(OpenFaceError::Decode)?;
        let mut results: Vec<HubModelSummary> = parsed
            .items
            .into_iter()
            .filter(|item| item.manifest.repo_type.eq_ignore_ascii_case("model"))
            .filter(|item| {
                item.manifest
                    .tags
                    .iter()
                    .any(|tag| tag.eq_ignore_ascii_case("gguf"))
                    || item
                        .manifest
                        .files
                        .iter()
                        .any(|f| f.path.to_ascii_lowercase().ends_with(".gguf"))
            })
            .filter_map(|item| {
                let repo_id = item.manifest.repo_id;
                if !valid_repo_id(&repo_id) {
                    return None;
                }
                let seeders = item.seeder_count.max(item.tracker_seeders);
                Some(HubModelSummary {
                    repo_id,
                    downloads: 0,
                    likes: 0,
                    tags: item.manifest.tags,
                    source: ModelSource::OpenFace,
                    seeders: Some(seeders),
                    total_size_bytes: (item.manifest.total_size_bytes > 0)
                        .then_some(item.manifest.total_size_bytes),
                })
            })
            .take(usize::from(limit))
            .collect();
        results.sort_by(|a, b| {
            b.seeders
                .unwrap_or(0)
                .cmp(&a.seeders.unwrap_or(0))
                .then_with(|| a.repo_id.cmp(&b.repo_id))
        });
        Ok(results)
    }

    /// Fetch the full manifest and GGUF file list for one OpenFace model repository.
    pub async fn get_repo(&self, repo_id: &str) -> Result<OpenFaceRepo> {
        let repo = repo_id.trim().trim_matches('/');
        if !valid_repo_id(repo) {
            return Err(OpenFaceError::InvalidRepoId {
                repo: repo.to_owned(),
            });
        }
        let mut url = self
            .origin
            .join("api/v1/repos/model")
            .map_err(OpenFaceError::InvalidOrigin)?;
        {
            let mut segments = url.path_segments_mut().map_err(|()| {
                OpenFaceError::InvalidOrigin(url::ParseError::RelativeUrlWithoutBase)
            })?;
            for part in repo.split('/') {
                segments.push(part);
            }
        }
        let resp = self.send_get(&url).await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(OpenFaceError::HttpStatus {
                status: status.as_u16(),
            });
        }
        let bytes = read_bounded_bytes(resp, MAX_JSON_BYTES).await?;
        let item: RepoItem = serde_json::from_slice(&bytes).map_err(OpenFaceError::Decode)?;
        let torrent_url = self.torrent_url(repo)?;
        let mut gguf_files: Vec<HubGgufFile> = item
            .manifest
            .files
            .iter()
            .filter(|f| {
                f.path.to_ascii_lowercase().ends_with(".gguf")
                    && valid_file_path(&f.path)
                    && !a206_core::is_companion_gguf_path(&f.path)
            })
            .map(|f| {
                let sha256 = f
                    .sha256
                    .as_deref()
                    .filter(|s| is_sha256_hex(s))
                    .map(str::to_ascii_lowercase);
                let quantization = parse_quantization(Path::new(&f.path));
                let split = a206_core::parse_gguf_split(&f.path);
                HubGgufFile {
                    path: f.path.clone(),
                    size_bytes: f.size_bytes,
                    quantization,
                    sha256,
                    download_url: torrent_url.clone(),
                    source: ModelSource::OpenFace,
                    split,
                }
            })
            .collect();
        gguf_files.sort_by(|a, b| a.path.cmp(&b.path));

        let tokenizer_file = TOKENIZER_PATHS.iter().find_map(|candidate| {
            item.manifest
                .files
                .iter()
                .find(|f| f.path == *candidate && valid_file_path(&f.path))
                .map(|f| OpenFaceFile {
                    path: f.path.clone(),
                    size_bytes: f.size_bytes,
                    sha256: f
                        .sha256
                        .as_deref()
                        .filter(|s| is_sha256_hex(s))
                        .map(str::to_ascii_lowercase),
                })
        });

        Ok(OpenFaceRepo {
            repo_id: repo.to_owned(),
            revision: item.manifest.revision,
            gguf_files,
            tokenizer_file,
            torrent_url,
            magnet_uri: item.manifest.magnet_uri.filter(|m| !m.is_empty()),
            seeders: item.seeder_count.max(item.tracker_seeders),
            total_size_bytes: item.manifest.total_size_bytes,
        })
    }

    /// List downloadable `.gguf` files in `repo_id` on OpenFace.
    pub async fn list_gguf_files(&self, repo_id: &str) -> Result<Vec<HubGgufFile>> {
        Ok(self.get_repo(repo_id).await?.gguf_files)
    }

    /// Download the raw `.torrent` file bytes for `repo_id`, bounded by [`MAX_TORRENT_BYTES`].
    pub async fn fetch_torrent_bytes(&self, repo_id: &str) -> Result<Vec<u8>> {
        let repo = repo_id.trim().trim_matches('/');
        if !valid_repo_id(repo) {
            return Err(OpenFaceError::InvalidRepoId {
                repo: repo.to_owned(),
            });
        }
        let url = self.torrent_url(repo)?;
        let parsed_url = Url::parse(&url).map_err(OpenFaceError::InvalidOrigin)?;
        let resp = self.send_get(&parsed_url).await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(OpenFaceError::MissingTorrent {
                repo: repo.to_owned(),
            });
        }
        if !status.is_success() {
            return Err(OpenFaceError::HttpStatus {
                status: status.as_u16(),
            });
        }
        read_bounded_bytes(resp, MAX_TORRENT_BYTES).await
    }

    fn torrent_url(&self, repo: &str) -> Result<String> {
        let mut url = self
            .origin
            .join("api/v1/repos/model")
            .map_err(OpenFaceError::InvalidOrigin)?;
        {
            let mut segments = url.path_segments_mut().map_err(|()| {
                OpenFaceError::InvalidOrigin(url::ParseError::RelativeUrlWithoutBase)
            })?;
            for part in repo.split('/') {
                segments.push(part);
            }
            segments.push("torrent");
        }
        Ok(url.to_string())
    }
}

fn is_safe_mirror_url(url: &Url) -> bool {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.port_or_known_default() != Some(443)
    {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            let lower = domain.to_ascii_lowercase();
            lower.contains('.')
                && lower != "localhost"
                && !lower.ends_with(".localhost")
                && !lower.ends_with(".local")
                && !lower.ends_with(".internal")
                && !lower.ends_with(".onion")
        }
        _ => false,
    }
}

/// Stream an HTTP response body into memory while strictly enforcing `limit`
/// before buffering each chunk (safe against missing or lying `Content-Length`).
async fn read_bounded_bytes(resp: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > limit as u64
    {
        return Err(OpenFaceError::PayloadTooLarge { limit });
    }
    let initial = resp
        .content_length()
        .map(|n| (n as usize).min(limit).min(64 * 1024))
        .unwrap_or(0);
    let mut out = Vec::with_capacity(initial);
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| OpenFaceError::Request(e.without_url()))?;
        if out.len().saturating_add(chunk.len()) > limit {
            return Err(OpenFaceError::PayloadTooLarge { limit });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[derive(Deserialize)]
struct MirrorsResponse {
    #[serde(default)]
    items: Vec<RawMirror>,
}

#[derive(Deserialize)]
struct RawMirror {
    id: String,
    name: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    network: String,
    url: String,
    #[serde(default)]
    primary: bool,
}

#[derive(Deserialize)]
struct ReposResponse {
    #[serde(default)]
    items: Vec<RepoItem>,
}

#[derive(Deserialize)]
struct RepoItem {
    manifest: RawManifest,
    #[serde(default)]
    seeder_count: u64,
    #[serde(default)]
    tracker_seeders: u64,
}

#[derive(Deserialize)]
struct RawManifest {
    repo_id: String,
    #[serde(default)]
    repo_type: String,
    #[serde(default)]
    revision: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    total_size_bytes: u64,
    #[serde(default)]
    magnet_uri: Option<String>,
    #[serde(default)]
    files: Vec<RawManifestFile>,
}

#[derive(Deserialize)]
struct RawManifestFile {
    path: String,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    sha256: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};

    #[tokio::test]
    async fn openface_client_lists_mirrors_searches_gguf_and_parses_splits() {
        let sha_a = "a".repeat(64);
        let sha_b = "b".repeat(64);
        let sha_tok = "c".repeat(64);
        let mirrors_json = serde_json::json!({
            "items": [
                {"id": "primary", "name": "OpenFace Primary", "region": "eu-fi", "network": "https", "url": "https://openface.co", "primary": true},
                {"id": "us", "name": "OpenFace US", "region": "us-il", "network": "https", "url": "https://us.mirror.openface.co", "primary": false},
                {"id": "tor", "name": "Onion", "region": "tor", "network": "tor", "url": "http://example.onion", "primary": false}
            ]
        });
        let repo_item = serde_json::json!({
            "seeder_count": 42,
            "tracker_seeders": 12,
            "manifest": {
                "repo_id": "acme/demo-gguf",
                "repo_type": "model",
                "revision": "deadbeef12345678",
                "tags": ["gguf"],
                "total_size_bytes": 3000,
                "magnet_uri": "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
                "files": [
                    {"path": "demo-Q4_K_M-00001-of-00002.gguf", "size_bytes": 1000, "sha256": sha_a},
                    {"path": "demo-Q4_K_M-00002-of-00002.gguf", "size_bytes": 1500, "sha256": sha_b},
                    {"path": "MTP/mtp-demo-Q4_K_M.gguf", "size_bytes": 400, "sha256": sha_a},
                    {"path": "mmproj-BF16.gguf", "size_bytes": 300, "sha256": sha_b},
                    {"path": "tokenizer.json", "size_bytes": 500, "sha256": sha_tok}
                ]
            }
        });
        let repos_json = serde_json::json!({
            "items": [
                repo_item.clone(),
                {
                    "seeder_count": 5,
                    "manifest": {
                        "repo_id": "acme/non-gguf",
                        "repo_type": "model",
                        "tags": ["safetensors"],
                        "files": [{"path": "weights.safetensors", "size_bytes": 10}]
                    }
                }
            ]
        });

        let app = Router::new()
            .route(
                "/api/v1/mirrors",
                get(move || {
                    let payload = mirrors_json.clone();
                    async move { axum::Json(payload) }
                }),
            )
            .route(
                "/api/v1/repos",
                get(move || {
                    let payload = repos_json.clone();
                    async move { axum::Json(payload) }
                }),
            )
            .route(
                "/api/v1/repos/model/acme/demo-gguf",
                get(move || {
                    let payload = repo_item.clone();
                    async move { axum::Json(payload) }
                }),
            )
            .route(
                "/api/v1/repos/model/acme/demo-gguf/torrent",
                get(|| async { b"d4:infod4:name4:testee".to_vec() }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });

        let client = OpenFaceClient::with_origin(&format!("http://{addr}")).unwrap();
        let mirrors = client.list_mirrors().await.unwrap();
        assert_eq!(mirrors.len(), 2);
        assert_eq!(mirrors[0].url, "https://us.mirror.openface.co");

        let found = client.search_gguf_models("demo", 10).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].repo_id, "acme/demo-gguf");
        assert_eq!(found[0].source, ModelSource::OpenFace);
        assert_eq!(found[0].seeders, Some(42));

        let repo = client.get_repo("acme/demo-gguf").await.unwrap();
        assert_eq!(repo.gguf_files.len(), 2);
        assert_eq!(repo.gguf_files[0].split.as_ref().unwrap().index, 1);
        assert_eq!(repo.gguf_files[0].split.as_ref().unwrap().total, 2);
        assert_eq!(repo.tokenizer_file.unwrap().path, "tokenizer.json");

        let torrent = client.fetch_torrent_bytes("acme/demo-gguf").await.unwrap();
        assert_eq!(torrent, b"d4:infod4:name4:testee");

        server.abort();
    }

    #[test]
    fn mirror_url_rejects_http_local_and_credentials() {
        assert!(OpenFaceClient::for_mirror(Some("https://us.mirror.openface.co")).is_ok());
        assert!(OpenFaceClient::for_mirror(Some("http://us.mirror.openface.co")).is_err());
        assert!(OpenFaceClient::for_mirror(Some("https://localhost")).is_err());
        assert!(OpenFaceClient::for_mirror(Some("https://user:pass@openface.co")).is_err());
        assert!(OpenFaceClient::for_mirror(Some("https://127.0.0.1")).is_err());
    }

    #[tokio::test]
    async fn bounded_stream_rejects_oversized_chunked_response_and_redacts_error_bodies() {
        let secret_marker = format!("internal-secret-{}", uuid::Uuid::new_v4().simple());
        let secret_for_route = secret_marker.clone();
        let app = Router::new()
            .route(
                "/oversized",
                get(|| async {
                    let stream = futures_util::stream::iter((0..8).map(|_| {
                        Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from(vec![b'x'; 1024]))
                    }));
                    axum::body::Body::from_stream(stream)
                }),
            )
            .route(
                "/api/v1/mirrors",
                get(move || {
                    let body = secret_for_route.clone();
                    async move { (axum::http::StatusCode::BAD_GATEWAY, body) }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });

        let resp = reqwest::get(format!("http://{addr}/oversized"))
            .await
            .unwrap();
        assert!(
            resp.content_length().is_none(),
            "chunked stream has no content-length"
        );
        let err = read_bounded_bytes(resp, 2048).await.unwrap_err();
        assert!(matches!(
            err,
            OpenFaceError::PayloadTooLarge { limit: 2048 }
        ));

        let client = OpenFaceClient::with_origin(&format!("http://{addr}")).unwrap();
        let err = client.list_mirrors().await.unwrap_err();
        assert!(matches!(err, OpenFaceError::HttpStatus { status: 502 }));
        assert!(
            !err.to_string().contains(&secret_marker),
            "upstream error body must not be reflected"
        );

        server.abort();
    }
}
