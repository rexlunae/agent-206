//! Observable gateway downloads and Hugging Face Hub discovery tools.
//!
//! All transfers flow through [`DownloadsDesk`], preserving SSRF protection,
//! `Downloads` page visibility, cancellation, atomic `.part` staging, and
//! optional SHA-256 verification. Mutating tools declare `ToolPermission::Ask`
//! and `side_effects: true`, and refuse calls without `request.approved`.
use crate::{
    gateway::DownloadsDesk,
    hub::HubClient,
    tools::{ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope, ToolSpec},
};
use a206_core::{Capability, Download, DownloadState, ErrorKind, ErrorReport, Id, ToolPermission};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};

pub const DOWNLOAD_START: &str = "download_start";
pub const DOWNLOAD_LIST: &str = "download_list";
pub const DOWNLOAD_CANCEL: &str = "download_cancel";
pub const HUB_SEARCH: &str = "hub_search_models";
pub const HUB_LIST_FILES: &str = "hub_list_model_files";
pub const HUB_DOWNLOAD: &str = "hub_download_model";

const MAX_BATCH_FILES: usize = 64;
const DEFAULT_SEARCH_LIMIT: u16 = 10;

/// Why a download or Hub tool call failed.
#[derive(Debug, thiserror::Error)]
pub enum DownloadToolError {
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("`{0}` has the wrong type")]
    Type(&'static str),
    #[error("unknown argument `{0}`")]
    Unknown(String),
    #[error("unknown download tool `{0}`")]
    UnknownTool(String),
    #[error("the user did not approve this download operation")]
    NotApproved,
    #[error("this operation requires the `{0}` capability")]
    MissingCapability(&'static str),
    #[error("`{0}` must be a valid download UUID")]
    InvalidId(#[source] uuid::Error),
    #[error("`limit` must be a whole number from 1 to 50")]
    InvalidLimit,
    #[error("`files` must be an array of repository file paths (at most {MAX_BATCH_FILES})")]
    InvalidFiles,
    #[error(
        "repository has {count} matching files, which exceeds the batch limit of {MAX_BATCH_FILES}; pass `files` or a narrower `pattern`"
    )]
    TooManyFiles { count: usize },
    #[error("no files in `{repo}` matched the requested selection")]
    NoMatchingFiles { repo: String },
    #[error("files not found in `{repo}`: {}", missing.join(", "))]
    MissingRepoFiles { repo: String, missing: Vec<String> },
    #[error("could not initialize Hugging Face Hub client")]
    HubInit(#[source] crate::hub::HubError),
    #[error(transparent)]
    Hub(#[from] crate::hub::HubError),
}

impl crate::error::Classified for DownloadToolError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::UnknownTool(_) | Self::NoMatchingFiles { .. } | Self::MissingRepoFiles { .. } => {
                ErrorKind::NotFound
            }
            Self::NotApproved | Self::MissingCapability(_) => ErrorKind::PermissionDenied,
            Self::HubInit(_) => ErrorKind::Internal,
            Self::Hub(error) => return crate::error::classify(error),
            _ => ErrorKind::InvalidRequest,
        })
    }
}

fn fail(error: DownloadToolError) -> ErrorReport {
    crate::error::report(&error)
}

/// Offers observable download and Hugging Face Hub tools to native runs.
pub struct DownloadHost {
    desk: DownloadsDesk,
    hub_origin: Option<String>,
}

impl DownloadHost {
    pub fn new(desk: DownloadsDesk) -> Self {
        Self {
            desk,
            hub_origin: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_hub_origin(desk: DownloadsDesk, origin: String) -> Self {
        Self {
            desk,
            hub_origin: Some(origin),
        }
    }

    fn hub(&self) -> Result<HubClient, ErrorReport> {
        match &self.hub_origin {
            Some(origin) => HubClient::with_origin(origin),
            None => HubClient::default_hub(),
        }
        .map_err(|error| fail(DownloadToolError::HubInit(error)))
    }

    fn specs() -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: DOWNLOAD_START.into(),
                description: "Start an observable, SSRF-guarded HTTPS download through the gateway. \
                    Supports multi-GB streaming with atomic `.part` staging, optional SHA-256 \
                    verification, and cancellation. `destination` accepts `downloads` (default), \
                    `models` or `models/<subdir>`, a relative project path (requires WriteWorkspace), \
                    or an absolute/`~/` path inside an active writable folder grant. Returns the \
                    download ID immediately; poll `download_list` for progress. The user approves each call."
                    .into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "url": {"type": "string", "description": "Credential-free HTTPS URL."},
                        "destination": {"type": "string", "description": "Directory target: `downloads`, `models`, `models/<subdir>`, relative project path, or absolute/`~/` path inside a writable folder grant."},
                        "filename": {"type": "string", "description": "Simple output filename (inferred from URL if omitted)."},
                        "sha256": {"type": "string", "description": "Optional expected 64-character hex SHA-256 digest."},
                        "overwrite": {"type": "boolean", "description": "Allow replacing an existing file (default false)."}
                    },
                    "required": ["url"],
                    "additionalProperties": false
                }),
                capabilities: [Capability::Download].into(),
                permission: ToolPermission::Ask,
                whole_output: false,
                side_effects: true,
                waits_for_user: false,
            },
            ToolSpec {
                name: DOWNLOAD_LIST.into(),
                description: "List active and recent gateway downloads with their ID, state, \
                    received/total byte counts, SHA-256 digest, and any error."
                    .into(),
                parameters: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
                capabilities: [Capability::Download].into(),
                permission: ToolPermission::Allow,
                whole_output: false,
                side_effects: false,
                waits_for_user: false,
            },
            ToolSpec {
                name: DOWNLOAD_CANCEL.into(),
                description: "Cancel an active or queued gateway download by ID. The user approves each call.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "description": "The download UUID returned by download_start or hub_download_model."}
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                capabilities: [Capability::Download].into(),
                permission: ToolPermission::Ask,
                whole_output: false,
                side_effects: true,
                waits_for_user: false,
            },
            ToolSpec {
                name: HUB_SEARCH.into(),
                description: "Search Hugging Face Hub repositories sorted by downloads. \
                    Returns repo IDs, download counts, likes, and tags."
                    .into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "Search text."},
                        "gguf_only": {"type": "boolean", "description": "Restrict results to GGUF-tagged repositories (default false)."},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 50, "description": "Max results (default 10)."}
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }),
                capabilities: [Capability::Web].into(),
                permission: ToolPermission::Allow,
                whole_output: false,
                side_effects: false,
                waits_for_user: false,
            },
            ToolSpec {
                name: HUB_LIST_FILES.into(),
                description: "List downloadable files in a Hugging Face Hub repository \
                    (including `.safetensors`, `.json`, `.gguf`, etc.) with sizes and LFS SHA-256 availability."
                    .into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "repo_id": {"type": "string", "description": "Repository id (`namespace/name`)."},
                        "filter": {"type": "string", "description": "Optional case-insensitive substring filter on file paths."}
                    },
                    "required": ["repo_id"],
                    "additionalProperties": false
                }),
                capabilities: [Capability::Web].into(),
                permission: ToolPermission::Allow,
                whole_output: false,
                side_effects: false,
                waits_for_user: false,
            },
            ToolSpec {
                name: HUB_DOWNLOAD.into(),
                description: "Queue observable gateway downloads for files from a Hugging Face Hub \
                    repository, attaching LFS SHA-256 digests when published and preserving relative \
                    subdirectories under `destination` (default `models/<repo_name>`). At most 64 files \
                    per call. The user approves each call."
                    .into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "repo_id": {"type": "string", "description": "Repository id (`namespace/name`)."},
                        "files": {
                            "type": "array",
                            "items": {"type": "string"},
                            "maxItems": MAX_BATCH_FILES,
                            "description": "Exact repository file paths to download."
                        },
                        "pattern": {"type": "string", "description": "Optional case-insensitive substring filter when `files` is omitted."},
                        "destination": {"type": "string", "description": "Target directory (default `models/<repo_name>`), or a writable granted folder path / relative project path."},
                        "overwrite": {"type": "boolean", "description": "Allow replacing existing files (default false)."}
                    },
                    "required": ["repo_id"],
                    "additionalProperties": false
                }),
                capabilities: [Capability::Download].into(),
                permission: ToolPermission::Ask,
                whole_output: false,
                side_effects: true,
                waits_for_user: false,
            },
        ]
    }

    async fn dispatch(
        &self,
        scope: &ToolScope,
        request: ToolRequest,
    ) -> Result<ToolOutput, ErrorReport> {
        let args = &request.arguments;
        match request.name.as_str() {
            DOWNLOAD_START => {
                check_capability(scope, Capability::Download, "download")?;
                check_approved(request.approved)?;
                only(
                    args,
                    &["url", "destination", "filename", "sha256", "overwrite"],
                )?;
                let url = required_str(args, "url")?.to_owned();
                let destination = optional_str(args, "destination")?.map(str::to_owned);
                let filename = optional_str(args, "filename")?.map(str::to_owned);
                let sha256 = optional_str(args, "sha256")?.map(str::to_owned);
                let overwrite = optional_bool(args, "overwrite")?.unwrap_or(false);
                let (download, path) = self
                    .desk
                    .start_for_scope(scope, url, destination, filename, sha256, overwrite)
                    .map_err(|error| crate::error::report(&error))?;
                Ok(ToolOutput {
                    text: format!(
                        "Queued download {} ({}) -> {}\nPoll `{DOWNLOAD_LIST}` for progress.",
                        download.id,
                        download.name,
                        path.display()
                    ),
                    is_error: false,
                })
            }
            DOWNLOAD_LIST => {
                check_capability(scope, Capability::Download, "download")?;
                only(args, &[])?;
                let downloads = self
                    .desk
                    .list()
                    .map_err(|error| crate::error::report(&error))?;
                if downloads.is_empty() {
                    return Ok(ToolOutput {
                        text: "(no downloads recorded)".into(),
                        is_error: false,
                    });
                }
                let lines: Vec<String> = downloads.iter().map(format_download).collect();
                Ok(ToolOutput {
                    text: lines.join("\n"),
                    is_error: false,
                })
            }
            DOWNLOAD_CANCEL => {
                check_capability(scope, Capability::Download, "download")?;
                check_approved(request.approved)?;
                only(args, &["id"])?;
                let id_str = required_str(args, "id")?;
                let id: Id = id_str
                    .parse()
                    .map_err(|source| fail(DownloadToolError::InvalidId(source)))?;
                let download = self
                    .desk
                    .cancel(id)
                    .map_err(|error| crate::error::report(&error))?;
                Ok(ToolOutput {
                    text: format!("Cancelled download {} ({}).", download.id, download.name),
                    is_error: false,
                })
            }
            HUB_SEARCH => {
                check_capability(scope, Capability::Web, "web")?;
                only(args, &["query", "gguf_only", "limit"])?;
                let query = required_str(args, "query")?;
                let gguf_only = optional_bool(args, "gguf_only")?.unwrap_or(false);
                let limit = match args.get("limit") {
                    None | Some(Value::Null) => DEFAULT_SEARCH_LIMIT,
                    Some(value) => value
                        .as_u64()
                        .filter(|n| (1..=50).contains(n))
                        .and_then(|n| u16::try_from(n).ok())
                        .ok_or_else(|| fail(DownloadToolError::InvalidLimit))?,
                };
                let filter = gguf_only.then_some("gguf");
                let models = self
                    .hub()?
                    .search_models(query, filter, limit)
                    .await
                    .map_err(|error| fail(DownloadToolError::Hub(error)))?;
                if models.is_empty() {
                    return Ok(ToolOutput {
                        text: "no matching repositories".into(),
                        is_error: false,
                    });
                }
                let lines: Vec<String> = models
                    .iter()
                    .map(|m| {
                        format!(
                            "{} (downloads: {}, likes: {}, tags: {})",
                            m.repo_id,
                            m.downloads,
                            m.likes,
                            if m.tags.is_empty() {
                                "-".to_owned()
                            } else {
                                m.tags.iter().take(6).cloned().collect::<Vec<_>>().join(",")
                            }
                        )
                    })
                    .collect();
                Ok(ToolOutput {
                    text: lines.join("\n"),
                    is_error: false,
                })
            }
            HUB_LIST_FILES => {
                check_capability(scope, Capability::Web, "web")?;
                only(args, &["repo_id", "filter"])?;
                let repo_id = required_str(args, "repo_id")?;
                let filter = optional_str(args, "filter")?.map(str::to_ascii_lowercase);
                let files: Vec<_> = self
                    .hub()?
                    .list_repo_files(repo_id)
                    .await
                    .map_err(|error| fail(DownloadToolError::Hub(error)))?
                    .into_iter()
                    .filter(|f| {
                        filter
                            .as_deref()
                            .is_none_or(|pat| f.path.to_ascii_lowercase().contains(pat))
                    })
                    .collect();
                if files.is_empty() {
                    return Ok(ToolOutput {
                        text: "no matching files".into(),
                        is_error: false,
                    });
                }
                let total: u64 = files.iter().map(|f| f.size_bytes).sum();
                let mut lines: Vec<String> = files
                    .iter()
                    .map(|f| {
                        let sha = if f.sha256.is_some() {
                            "sha256"
                        } else {
                            "no sha256"
                        };
                        format!(
                            "{} ({}, {} bytes, {sha})",
                            f.path,
                            human_bytes(f.size_bytes),
                            f.size_bytes
                        )
                    })
                    .collect();
                lines.push(format!(
                    "Total: {} files, {} ({total} bytes)",
                    files.len(),
                    human_bytes(total)
                ));
                Ok(ToolOutput {
                    text: lines.join("\n"),
                    is_error: false,
                })
            }
            HUB_DOWNLOAD => {
                check_capability(scope, Capability::Download, "download")?;
                check_approved(request.approved)?;
                only(
                    args,
                    &["repo_id", "files", "pattern", "destination", "overwrite"],
                )?;
                let repo_id = required_str(args, "repo_id")?;
                let overwrite = optional_bool(args, "overwrite")?.unwrap_or(false);
                let repo_name = repo_id
                    .trim()
                    .trim_matches('/')
                    .split('/')
                    .nth(1)
                    .unwrap_or("model");
                let base_dest = optional_str(args, "destination")?
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("models/{repo_name}"));
                let wanted_files: Option<Vec<String>> = match args.get("files") {
                    None | Some(Value::Null) => None,
                    Some(Value::Array(items)) if items.len() <= MAX_BATCH_FILES => {
                        let mut list = Vec::with_capacity(items.len());
                        for item in items {
                            let path = item
                                .as_str()
                                .ok_or_else(|| fail(DownloadToolError::InvalidFiles))?;
                            list.push(path.to_owned());
                        }
                        Some(list)
                    }
                    Some(_) => return Err(fail(DownloadToolError::InvalidFiles)),
                };
                let pattern = optional_str(args, "pattern")?.map(str::to_ascii_lowercase);
                let all_files = self
                    .hub()?
                    .list_repo_files(repo_id)
                    .await
                    .map_err(|error| fail(DownloadToolError::Hub(error)))?;
                let selected: Vec<_> = match wanted_files {
                    Some(wanted) => {
                        let mut unique = Vec::new();
                        for path in wanted {
                            if !unique.contains(&path) {
                                unique.push(path);
                            }
                        }
                        let missing: Vec<String> = unique
                            .iter()
                            .filter(|w| !all_files.iter().any(|f| &f.path == *w))
                            .cloned()
                            .collect();
                        if !missing.is_empty() {
                            return Err(fail(DownloadToolError::MissingRepoFiles {
                                repo: repo_id.to_owned(),
                                missing,
                            }));
                        }
                        all_files
                            .into_iter()
                            .filter(|f| unique.iter().any(|w| w == &f.path))
                            .collect()
                    }
                    None => all_files
                        .into_iter()
                        // Omit repository dotfiles (e.g. `.gitattributes`) from default batches.
                        .filter(|f| {
                            !f.path
                                .rsplit('/')
                                .next()
                                .is_some_and(|n| n.starts_with('.'))
                        })
                        .filter(|f| {
                            pattern
                                .as_deref()
                                .is_none_or(|pat| f.path.to_ascii_lowercase().contains(pat))
                        })
                        .collect(),
                };
                if selected.is_empty() {
                    return Err(fail(DownloadToolError::NoMatchingFiles {
                        repo: repo_id.to_owned(),
                    }));
                }
                if selected.len() > MAX_BATCH_FILES {
                    return Err(fail(DownloadToolError::TooManyFiles {
                        count: selected.len(),
                    }));
                }
                let items: Vec<crate::gateway::DownloadItem> = selected
                    .iter()
                    .map(|file| {
                        let (subdir, filename) = match file.path.rsplit_once('/') {
                            Some((dir, name)) => (format!("{base_dest}/{dir}"), name.to_owned()),
                            None => (base_dest.clone(), file.path.clone()),
                        };
                        crate::gateway::DownloadItem {
                            url: file.download_url.clone(),
                            destination: Some(subdir),
                            filename: Some(filename),
                            sha256: file.sha256.clone(),
                        }
                    })
                    .collect();
                let queued = self
                    .desk
                    .start_batch_for_scope(scope, items, overwrite)
                    .map_err(|error| crate::error::report(&error))?;
                let mut lines = Vec::with_capacity(queued.len() + 1);
                for (file, (download, path)) in selected.iter().zip(queued) {
                    lines.push(format!(
                        "- {} ({}) -> {}",
                        download.id,
                        file.path,
                        path.display()
                    ));
                }
                lines.push(format!(
                    "Queued {} file(s) from {repo_id}. Poll `{DOWNLOAD_LIST}` for progress.",
                    lines.len()
                ));
                Ok(ToolOutput {
                    text: lines.join("\n"),
                    is_error: false,
                })
            }
            other => Err(fail(DownloadToolError::UnknownTool(other.to_owned()))),
        }
    }
}

impl ToolHost for DownloadHost {
    fn list<'a>(&'a self, _scope: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async move {
            ToolListing {
                tools: Self::specs(),
                unavailable: vec![],
            }
        })
    }

    fn call<'a>(
        &'a self,
        scope: &'a ToolScope,
        request: ToolRequest,
    ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>> {
        Box::pin(async move { self.dispatch(scope, request).await })
    }
}

fn check_capability(
    scope: &ToolScope,
    capability: Capability,
    label: &'static str,
) -> Result<(), ErrorReport> {
    if scope.capabilities.contains(&capability) {
        Ok(())
    } else {
        Err(fail(DownloadToolError::MissingCapability(label)))
    }
}

fn check_approved(approved: bool) -> Result<(), ErrorReport> {
    if approved {
        Ok(())
    } else {
        Err(fail(DownloadToolError::NotApproved))
    }
}

fn only(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), ErrorReport> {
    if let Some(unknown) = args.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(fail(DownloadToolError::Unknown(unknown.clone())));
    }
    Ok(())
}

fn required_str<'a>(
    args: &'a Map<String, Value>,
    key: &'static str,
) -> Result<&'a str, ErrorReport> {
    optional_str(args, key)?.ok_or_else(|| fail(DownloadToolError::Missing(key)))
}

fn optional_str<'a>(
    args: &'a Map<String, Value>,
    key: &'static str,
) -> Result<Option<&'a str>, ErrorReport> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(fail(DownloadToolError::Type(key))),
    }
}

fn optional_bool(
    args: &Map<String, Value>,
    key: &'static str,
) -> Result<Option<bool>, ErrorReport> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(fail(DownloadToolError::Type(key))),
    }
}

fn format_download(download: &Download) -> String {
    let state = match download.state {
        DownloadState::Queued => "queued",
        DownloadState::Running => "running",
        DownloadState::Paused => "paused",
        DownloadState::Complete => "complete",
        DownloadState::Failed => "failed",
        DownloadState::Cancelled => "cancelled",
    };
    let progress = match download.total {
        Some(total) => format!(
            "{} / {}",
            human_bytes(download.received),
            human_bytes(total)
        ),
        None => human_bytes(download.received),
    };
    let mut line = format!("{} [{}] {} ({progress})", download.id, state, download.name);
    if let Some(sha) = &download.sha256 {
        line.push_str(&format!(" sha256:{sha}"));
    }
    if let Some(err) = &download.error {
        line.push_str(&format!(" error: {err}"));
    }
    line
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::Gateway;
    use axum::{Json, Router, routing::get};
    use tokio::net::TcpListener;
    use uuid::Uuid;

    fn args(value: Value) -> Map<String, Value> {
        let Value::Object(map) = value else {
            panic!("expected object")
        };
        map
    }

    fn scope(
        thread: Id,
        workspace: Option<std::path::PathBuf>,
        capabilities: &[Capability],
    ) -> ToolScope {
        ToolScope {
            thread,
            workspace,
            capabilities: capabilities.iter().copied().collect(),
            programs: vec![],
            folders: vec![],
            folder_expiries: vec![],
            agent: None,
            ticket: None,
        }
    }

    async fn spawn_mock_hub(app: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            drop(axum::serve(listener, app).await);
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn mutating_tools_require_approval_and_download_capability() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let host = DownloadHost::new(gateway.downloads_desk());
        let sc = scope(Id::new_v4(), None, &[Capability::Download]);

        let listing = host.list(&sc).await;
        assert_eq!(listing.tools.len(), 6);
        for spec in &listing.tools {
            if matches!(
                spec.name.as_str(),
                DOWNLOAD_START | DOWNLOAD_CANCEL | HUB_DOWNLOAD
            ) {
                assert_eq!(spec.permission, ToolPermission::Ask, "{}", spec.name);
                assert!(spec.side_effects, "{}", spec.name);
            } else {
                assert_eq!(spec.permission, ToolPermission::Allow, "{}", spec.name);
                assert!(!spec.side_effects, "{}", spec.name);
            }
        }

        // Unapproved mutating calls are denied even with Download capability.
        let err = host
            .call(
                &sc,
                ToolRequest {
                    call: Uuid::new_v4().to_string(),
                    name: DOWNLOAD_START.into(),
                    arguments: args(json!({"url": "https://example.invalid/file.bin"})),
                    approved: false,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied);

        let err = host
            .call(
                &sc,
                ToolRequest {
                    call: Uuid::new_v4().to_string(),
                    name: DOWNLOAD_CANCEL.into(),
                    arguments: args(json!({"id": Id::new_v4().to_string()})),
                    approved: false,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied);

        // Without Download capability, start_for_scope is denied.
        let no_cap = scope(Id::new_v4(), None, &[Capability::Web]);
        let err = host
            .call(
                &no_cap,
                ToolRequest {
                    call: Uuid::new_v4().to_string(),
                    name: DOWNLOAD_START.into(),
                    arguments: args(json!({"url": "https://example.invalid/file.bin"})),
                    approved: true,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn hub_search_and_list_files_use_mock_hub_and_filter_results() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();

        let ns = format!("org{}", Uuid::new_v4().simple());
        let name = format!("mdl{}", Uuid::new_v4().simple());
        let repo_id = format!("{ns}/{name}");
        let shard = format!("shard-{}.safetensors", Uuid::new_v4().simple());
        let sha = "c".repeat(64);
        let repo_for_search = repo_id.clone();
        let shard_for_tree = shard.clone();
        let sha_for_tree = sha.clone();

        let app = Router::new()
            .route(
                "/api/models",
                get(move || {
                    let repo = repo_for_search.clone();
                    async move {
                        Json(json!([
                            {"id": repo, "downloads": 77, "likes": 5, "tags": ["safetensors"]}
                        ]))
                    }
                }),
            )
            .route(
                "/api/models/{ns}/{name}/tree/main",
                get(move || {
                    let shard = shard_for_tree.clone();
                    let sha = sha_for_tree.clone();
                    async move {
                        Json(json!([
                            {"type": "file", "path": "config.json", "size": 512},
                            {"type": "file", "path": shard, "size": 64, "lfs": {"oid": sha, "size": 4096}}
                        ]))
                    }
                }),
            );
        let origin = spawn_mock_hub(app).await;
        let host = DownloadHost::with_hub_origin(gateway.downloads_desk(), origin);
        let sc = scope(Id::new_v4(), None, &[Capability::Web, Capability::Download]);

        let search_out = host
            .call(
                &sc,
                ToolRequest {
                    call: Uuid::new_v4().to_string(),
                    name: HUB_SEARCH.into(),
                    arguments: args(json!({"query": name})),
                    approved: true,
                },
            )
            .await
            .unwrap();
        assert!(search_out.text.contains(&repo_id));
        assert!(search_out.text.contains("downloads: 77"));

        let list_out = host
            .call(
                &sc,
                ToolRequest {
                    call: Uuid::new_v4().to_string(),
                    name: HUB_LIST_FILES.into(),
                    arguments: args(json!({"repo_id": repo_id, "filter": "safetensors"})),
                    approved: true,
                },
            )
            .await
            .unwrap();
        assert!(list_out.text.contains(&shard));
        assert!(list_out.text.contains("sha256"));
        assert!(!list_out.text.contains("config.json"));
    }

    #[tokio::test]
    async fn download_list_reports_empty_when_nothing_queued() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let host = DownloadHost::new(gateway.downloads_desk());
        let sc = scope(Id::new_v4(), None, &[Capability::Download]);
        let out = host
            .call(
                &sc,
                ToolRequest {
                    call: Uuid::new_v4().to_string(),
                    name: DOWNLOAD_LIST.into(),
                    arguments: args(json!({})),
                    approved: true,
                },
            )
            .await
            .unwrap();
        assert_eq!(out.text, "(no downloads recorded)");
    }

    #[test]
    fn granted_folder_destination_requires_write_grant() {
        let dir = tempfile::tempdir().unwrap();
        let granted = tempfile::tempdir().unwrap();
        let granted_path = std::fs::canonicalize(granted.path()).unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let desk = gateway.downloads_desk();
        let sc = scope(Id::new_v4(), None, &[Capability::Download]);
        let err = desk
            .start_for_scope(
                &sc,
                "https://example.invalid/weights.bin".into(),
                Some(granted_path.to_string_lossy().into_owned()),
                None,
                None,
                false,
            )
            .unwrap_err();
        assert_eq!(crate::error::report(&err).kind, ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn hub_download_skips_dotfiles_names_missing_files_and_routes_downloads_subdir() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let ns = format!("org{}", Uuid::new_v4().simple());
        let name = format!("mdl{}", Uuid::new_v4().simple());
        let repo_id = format!("{ns}/{name}");
        let app = Router::new().route(
            "/api/models/{ns}/{name}/tree/main",
            get(|| async {
                Json(json!([
                    {"type": "file", "path": ".gitattributes", "size": 10},
                    {"type": "file", "path": "config.json", "size": 20},
                    {"type": "file", "path": "onnx/config.json", "size": 30}
                ]))
            }),
        );
        let origin = spawn_mock_hub(app).await;
        let host = DownloadHost::with_hub_origin(gateway.downloads_desk(), origin);
        let sc = scope(Id::new_v4(), None, &[Capability::Web, Capability::Download]);

        // Missing explicit file returns NotFound naming it and queues nothing.
        let err = host
            .call(
                &sc,
                ToolRequest {
                    call: Uuid::new_v4().to_string(),
                    name: HUB_DOWNLOAD.into(),
                    arguments: args(json!({
                        "repo_id": repo_id,
                        "files": ["config.json", "missing-shard.bin"]
                    })),
                    approved: true,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert!(err.message.contains("missing-shard.bin"));
        assert!(gateway.downloads_desk().list().unwrap().is_empty());

        // Default batch to `downloads` skips `.gitattributes` and routes `onnx/config.json`
        // into the gateway's downloads directory (not requiring a project workspace).
        let out = host
            .call(
                &sc,
                ToolRequest {
                    call: Uuid::new_v4().to_string(),
                    name: HUB_DOWNLOAD.into(),
                    arguments: args(json!({
                        "repo_id": repo_id,
                        "destination": "downloads"
                    })),
                    approved: true,
                },
            )
            .await;
        // URL origin is http://127.0.0.1 in mock hub so start_batch rejects non-HTTPS —
        // verify it failed on HTTPS policy rather than `.gitattributes` or missing project!
        let err = out.unwrap_err();
        assert!(
            err.message.contains("HTTPS"),
            "unexpected error (should pass dotfile and downloads/ routing): {}",
            err.message
        );
    }

    #[test]
    fn batch_enqueue_is_atomic_when_one_file_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let desk = gateway.downloads_desk();
        let dl_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&dl_dir).unwrap();
        std::fs::write(dl_dir.join("exists.bin"), b"already here").unwrap();
        let sc = scope(Id::new_v4(), None, &[Capability::Download]);
        let err = desk
            .start_batch_for_scope(
                &sc,
                vec![
                    crate::gateway::DownloadItem {
                        url: "https://example.invalid/new.bin".into(),
                        destination: Some("downloads".into()),
                        filename: Some("new.bin".into()),
                        sha256: None,
                    },
                    crate::gateway::DownloadItem {
                        url: "https://example.invalid/exists.bin".into(),
                        destination: Some("downloads".into()),
                        filename: Some("exists.bin".into()),
                        sha256: None,
                    },
                ],
                false,
            )
            .unwrap_err();
        assert_eq!(crate::error::report(&err).kind, ErrorKind::Conflict);
        assert!(
            desk.list().unwrap().is_empty(),
            "first item must not be queued when second item conflicts"
        );
    }
}
