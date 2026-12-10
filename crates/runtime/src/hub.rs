//! Hugging Face Hub GGUF model search and file listing client.
//!
//! Portions of the Hub API parsing, repo ID validation, and GGUF quantization tag
//! extraction are adapted from RustyClaw (MIT License, `rustyclaw-core/src/engines/hub.rs`
//! and `joshua.rs`), rewritten with Agent 206's typed errors and offline-testable client.

use a206_core::{ErrorKind, HubGgufFile, HubModelSummary};
use serde::Deserialize;
use std::path::Path;
use std::time::Duration;
use url::Url;

/// Default Hugging Face Hub origin.
pub const DEFAULT_HUB_ORIGIN: &str = "https://huggingface.co";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_LIMIT: u16 = 50;

#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("enter a search query")]
    EmptyQuery,
    #[error("'{repo}' is not a valid Hugging Face repository id (expected namespace/name)")]
    InvalidRepoId { repo: String },
    #[error("'{path}' is not a valid repository file path")]
    InvalidFilePath { path: String },
    #[error("'{path}' has no SHA-256 digest on Hugging Face Hub and cannot be verified")]
    MissingDigest { path: String },
    #[error("invalid Hugging Face Hub origin")]
    InvalidOrigin(#[source] url::ParseError),
    #[error("could not build HTTP client for Hugging Face Hub")]
    Client(#[source] reqwest::Error),
    #[error("Hugging Face Hub request failed")]
    Request(#[source] reqwest::Error),
    #[error("Hugging Face Hub returned HTTP {status}: {detail}")]
    HttpStatus { status: u16, detail: String },
    #[error("could not decode Hugging Face Hub response")]
    Decode(#[source] reqwest::Error),
}

impl crate::error::Classified for HubError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::EmptyQuery | Self::InvalidRepoId { .. } | Self::InvalidFilePath { .. } => {
                ErrorKind::InvalidRequest
            }
            Self::InvalidOrigin(_) | Self::Client(_) => ErrorKind::Internal,
            Self::Request(_)
            | Self::HttpStatus { .. }
            | Self::Decode(_)
            | Self::MissingDigest { .. } => ErrorKind::Provider,
        })
    }
}

pub type Result<T, E = HubError> = std::result::Result<T, E>;

/// Client for Hugging Face Hub GGUF discovery.
#[derive(Clone)]
pub struct HubClient {
    origin: Url,
    http: reqwest::Client,
}

impl HubClient {
    /// Construct a client targeting the public Hugging Face Hub.
    pub fn default_hub() -> Result<Self> {
        Self::with_origin(DEFAULT_HUB_ORIGIN)
    }

    /// Construct a client targeting a custom origin (used for offline tests).
    pub fn with_origin(origin: &str) -> Result<Self> {
        let origin = Url::parse(origin).map_err(HubError::InvalidOrigin)?;
        let http = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .user_agent("agent-206")
            .build()
            .map_err(HubError::Client)?;
        Ok(Self { origin, http })
    }

    /// Search Hugging Face Hub for GGUF repositories, sorted by downloads descending.
    pub async fn search_gguf_models(
        &self,
        query: &str,
        limit: u16,
    ) -> Result<Vec<HubModelSummary>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(HubError::EmptyQuery);
        }
        let limit = limit.clamp(1, MAX_LIMIT);
        let mut url = self
            .origin
            .join("api/models")
            .map_err(HubError::InvalidOrigin)?;
        url.query_pairs_mut()
            .append_pair("search", query)
            .append_pair("filter", "gguf")
            .append_pair("sort", "downloads")
            .append_pair("direction", "-1")
            .append_pair("limit", &limit.to_string());

        let resp = self.http.get(url).send().await.map_err(HubError::Request)?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(HubError::HttpStatus {
                status: status.as_u16(),
                detail: truncate_detail(&body),
            });
        }

        let raw: Vec<RawHubModel> = resp.json().await.map_err(HubError::Decode)?;
        Ok(raw
            .into_iter()
            .filter_map(RawHubModel::into_summary)
            .collect())
    }

    /// List downloadable `.gguf` files in `repo_id`, including LFS SHA-256 digests and sizes.
    pub async fn list_gguf_files(&self, repo_id: &str) -> Result<Vec<HubGgufFile>> {
        let repo = repo_id.trim().trim_matches('/');
        if !valid_repo_id(repo) {
            return Err(HubError::InvalidRepoId {
                repo: repo.to_owned(),
            });
        }
        let mut url = self
            .origin
            .join(&format!("api/models/{repo}/tree/main"))
            .map_err(HubError::InvalidOrigin)?;
        url.query_pairs_mut().append_pair("recursive", "true");

        let resp = self.http.get(url).send().await.map_err(HubError::Request)?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(HubError::HttpStatus {
                status: status.as_u16(),
                detail: truncate_detail(&body),
            });
        }

        let entries: Vec<TreeEntry> = resp.json().await.map_err(HubError::Decode)?;
        let mut files: Vec<HubGgufFile> = entries
            .into_iter()
            .filter(|entry| {
                entry.kind == "file"
                    && entry.path.to_ascii_lowercase().ends_with(".gguf")
                    && valid_file_path(&entry.path)
            })
            .filter_map(|entry| {
                let size_bytes = entry
                    .lfs
                    .as_ref()
                    .and_then(|lfs| lfs.size)
                    .unwrap_or(entry.size);
                let sha256 = entry
                    .lfs
                    .as_ref()
                    .and_then(|lfs| lfs.oid.as_deref())
                    .filter(|oid| is_sha256_hex(oid))
                    .map(str::to_ascii_lowercase);
                let quantization = parse_quantization(Path::new(&entry.path));
                let download_url = self.resolve_download_url(repo, &entry.path).ok()?;
                Some(HubGgufFile {
                    path: entry.path,
                    size_bytes,
                    quantization,
                    sha256,
                    download_url,
                })
            })
            .collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    /// Build a validated direct download URL for a file inside a Hub repo.
    pub fn resolve_download_url(&self, repo_id: &str, file_path: &str) -> Result<String> {
        let repo = repo_id.trim().trim_matches('/');
        if !valid_repo_id(repo) {
            return Err(HubError::InvalidRepoId {
                repo: repo.to_owned(),
            });
        }
        let path = file_path.trim().trim_start_matches('/');
        if !valid_file_path(path) {
            return Err(HubError::InvalidFilePath {
                path: file_path.to_owned(),
            });
        }
        let mut url = self.origin.clone();
        {
            let Ok(mut segments) = url.path_segments_mut() else {
                return Err(HubError::InvalidRepoId {
                    repo: repo.to_owned(),
                });
            };
            segments.pop_if_empty();
            for part in repo.split('/') {
                segments.push(part);
            }
            segments.push("resolve");
            segments.push("main");
            for part in path.split('/') {
                segments.push(part);
            }
        }
        Ok(url.to_string())
    }
}

/// Validate a Hugging Face repository id (`namespace/name`) without path traversal or URL metacharacters.
pub fn valid_repo_id(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let (Some(ns), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    [ns, name].iter().all(|seg| {
        !seg.is_empty()
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            && *seg != "."
            && *seg != ".."
    })
}

/// Validate a relative repository file path (no `..`, no empty segments, no control/shell chars).
pub fn valid_file_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.ends_with('/') {
        return false;
    }
    path.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && !seg.starts_with('-')
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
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

/// Extract a GGUF quantization tag (e.g. `Q4_K_M`, `Q8_0`, `IQ4_XS`, `F16`, `BF16`) from a filename.
pub fn parse_quantization(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_string_lossy().to_ascii_uppercase();
    for part in stem.split(['-', '.']) {
        if is_quant_token(part) {
            return Some(part.to_owned());
        }
        // Handle underscore-separated filenames like `model_Q4_K_M.gguf`
        if let Some(found) = find_quant_in_underscored(part) {
            return Some(found);
        }
    }
    None
}

fn is_quant_token(token: &str) -> bool {
    if matches!(token, "F16" | "F32" | "BF16") {
        return true;
    }
    let bytes = token.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'Q' && bytes[1].is_ascii_digit() {
        return token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    if bytes.len() >= 3 && bytes[0] == b'I' && bytes[1] == b'Q' && bytes[2].is_ascii_digit() {
        return token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    false
}

fn find_quant_in_underscored(segment: &str) -> Option<String> {
    let parts: Vec<&str> = segment.split('_').collect();
    for idx in 0..parts.len() {
        let candidate = parts[idx..].join("_");
        if is_quant_token(&candidate) {
            return Some(candidate);
        }
        if is_quant_token(parts[idx]) {
            return Some(parts[idx].to_owned());
        }
    }
    None
}

#[derive(Deserialize)]
struct RawHubModel {
    #[serde(default)]
    id: Option<String>,
    #[serde(rename = "modelId", default)]
    model_id: Option<String>,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    likes: u64,
    #[serde(default)]
    tags: Vec<String>,
}

impl RawHubModel {
    fn into_summary(self) -> Option<HubModelSummary> {
        let repo_id = self.id.or(self.model_id)?;
        if !valid_repo_id(&repo_id) {
            return None;
        }
        Some(HubModelSummary {
            repo_id,
            downloads: self.downloads,
            likes: self.likes,
            tags: self.tags,
        })
    }
}

#[derive(Deserialize)]
struct TreeEntry {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    lfs: Option<LfsMetadata>,
}

#[derive(Deserialize)]
struct LfsMetadata {
    #[serde(default)]
    oid: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::get};
    use serde_json::json;
    use tokio::net::TcpListener;
    use uuid::Uuid;

    async fn spawn_mock_hub(app: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            drop(axum::serve(listener, app).await);
        });
        format!("http://{addr}")
    }

    #[test]
    fn repo_id_and_file_path_reject_traversal_and_metacharacters() {
        let ns = format!("org-{}", Uuid::new_v4().simple());
        let repo = format!("repo-{}", Uuid::new_v4().simple());
        assert!(valid_repo_id(&format!("{ns}/{repo}")));
        for bad in [
            "bare", "a/b/c", "/a", "a/", "../x", "a/..", "a/b?x=1", "a/b#c", "a/b c",
        ] {
            assert!(!valid_repo_id(bad), "expected invalid repo id: {bad}");
        }

        assert!(valid_file_path("sub/weights-Q4_K_M.gguf"));
        for bad in [
            "",
            "/abs.gguf",
            "../escape.gguf",
            "sub/../x.gguf",
            "-flag.gguf",
            "a;b.gguf",
            "a b.gguf",
        ] {
            assert!(!valid_file_path(bad), "expected invalid file path: {bad}");
        }
    }

    #[test]
    fn quantization_tag_is_extracted_from_filenames() {
        let prefix = Uuid::new_v4().simple().to_string();
        assert_eq!(
            parse_quantization(Path::new(&format!("{prefix}-Q4_K_M.gguf"))),
            Some("Q4_K_M".to_owned())
        );
        assert_eq!(
            parse_quantization(Path::new(&format!("{prefix}_iq4_xs.gguf"))),
            Some("IQ4_XS".to_owned())
        );
        assert_eq!(
            parse_quantization(Path::new(&format!("{prefix}-bf16.gguf"))),
            Some("BF16".to_owned())
        );
        assert_eq!(
            parse_quantization(Path::new(&format!("{prefix}-plain.gguf"))),
            None
        );
    }

    #[tokio::test]
    async fn search_and_list_files_parse_hub_responses_including_lfs_sha256() {
        let ns = format!("ns{}", Uuid::new_v4().simple());
        let name = format!("m{}", Uuid::new_v4().simple());
        let repo_id = format!("{ns}/{name}");
        let file_a = format!("{name}-Q4_K_M.gguf");
        let sha_a = "a".repeat(64);
        let repo_for_search = repo_id.clone();
        let file_for_tree = file_a.clone();
        let sha_for_tree = sha_a.clone();

        let app = Router::new()
            .route(
                "/api/models",
                get(move || {
                    let repo = repo_for_search.clone();
                    async move {
                        Json(json!([
                            {"id": repo, "downloads": 4200, "likes": 12, "tags": ["gguf"]},
                            {"id": "bad/../repo", "downloads": 9999}
                        ]))
                    }
                }),
            )
            .route(
                "/api/models/{ns}/{name}/tree/main",
                get(move || {
                    let file = file_for_tree.clone();
                    let sha = sha_for_tree.clone();
                    async move {
                        Json(json!([
                            {"type": "file", "path": "README.md", "size": 100},
                            {"type": "file", "path": file, "size": 128, "lfs": {"oid": sha, "size": 2500000000u64}},
                            {"type": "directory", "path": "nested"}
                        ]))
                    }
                }),
            );

        let origin = spawn_mock_hub(app).await;
        let client = HubClient::with_origin(&origin).unwrap();

        let found = client.search_gguf_models(&name, 10).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].repo_id, repo_id);
        assert_eq!(found[0].downloads, 4200);

        let files = client.list_gguf_files(&repo_id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, file_a);
        assert_eq!(files[0].size_bytes, 2_500_000_000);
        assert_eq!(files[0].quantization.as_deref(), Some("Q4_K_M"));
        assert_eq!(files[0].sha256.as_deref(), Some(sha_a.as_str()));
        assert!(
            files[0]
                .download_url
                .ends_with(&format!("/{repo_id}/resolve/main/{file_a}"))
        );
    }
}
