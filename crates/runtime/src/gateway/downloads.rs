//! Gateway-brokered downloads handle for agent tools (`DownloadHost`).
//!
//! Reuses the gateway's observable `Store::state.downloads` lifecycle,
//! `EventKind::DownloadChanged` events, cancellation map, SSRF-guarded
//! `network::public_get`, atomic `.part` staging, and optional SHA-256 checks.
use super::{Gateway, GatewayError, Result, poisoned};
use crate::{error::check, folders::Protected, tools::ToolScope};
use a206_core::{Capability, Download, DownloadState, EventKind, Id};
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

/// One requested transfer inside a single or batch download operation.
#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub url: String,
    pub destination: Option<String>,
    pub filename: Option<String>,
    pub sha256: Option<String>,
}

/// What kind of root an authorized download destination resolved into.
enum DestinationRoot {
    /// Gateway downloads dir (`store.root/downloads`) or Joshua models dir (`~/models`).
    GatewayManaged(PathBuf),
    /// Conversation's project workspace (requires `WriteWorkspace`).
    Workspace { root: PathBuf },
    /// A user-granted writable folder for this conversation (re-checked at publish time).
    GrantedFolder { root: PathBuf },
}

impl DestinationRoot {
    fn path(&self) -> &Path {
        match self {
            Self::GatewayManaged(path)
            | Self::Workspace { root: path }
            | Self::GrantedFolder { root: path } => path,
        }
    }
}

struct PreparedItem {
    url: String,
    target_dir: PathBuf,
    file_name: String,
    final_path: PathBuf,
    auth_root: Arc<DestinationRoot>,
    download: Download,
}

/// Narrow handle exposing observable gateway downloads to [`crate::download_tool::DownloadHost`].
#[derive(Clone)]
pub struct DownloadsDesk {
    gateway: Gateway,
}

impl Gateway {
    pub(crate) fn downloads_desk(&self) -> DownloadsDesk {
        DownloadsDesk {
            gateway: self.clone(),
        }
    }
}

impl DownloadsDesk {
    /// Return a snapshot of all recorded downloads (active and historical).
    pub fn list(&self) -> Result<Vec<Download>> {
        Ok(self.gateway.lock()?.state.downloads.clone())
    }

    /// Cancel an active or queued download.
    pub fn cancel(&self, id: Id) -> Result<Download> {
        let mut store = self.gateway.lock()?;
        let download = store
            .state
            .downloads
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or(GatewayError::NotFound("download not found"))?;
        check(
            download.state.is_incomplete(),
            GatewayError::Conflict("download is no longer running"),
        )?;
        download.state = DownloadState::Cancelled;
        if let Some(token) = self
            .gateway
            .downloads
            .lock()
            .map_err(poisoned("transfer"))?
            .get(&id)
        {
            token.cancel();
        }
        let event = download.clone();
        store.persist(Some(EventKind::DownloadChanged(event.clone())))?;
        Ok(event)
    }

    /// Queue one observable gateway download on behalf of `scope`.
    pub fn start_for_scope(
        &self,
        scope: &ToolScope,
        url: String,
        destination: Option<String>,
        filename: Option<String>,
        sha256: Option<String>,
        overwrite: bool,
    ) -> Result<(Download, PathBuf)> {
        let mut queued = self.start_batch_for_scope(
            scope,
            vec![DownloadItem {
                url,
                destination,
                filename,
                sha256,
            }],
            overwrite,
        )?;
        queued
            .pop()
            .ok_or(GatewayError::Invalid("no download items provided"))
    }

    /// Atomically validate, persist, and start a batch of observable gateway
    /// downloads on behalf of `scope`. If any item fails validation or conflicts
    /// with an existing file or active transfer, zero transfers are queued.
    pub fn start_batch_for_scope(
        &self,
        scope: &ToolScope,
        items: Vec<DownloadItem>,
        overwrite: bool,
    ) -> Result<Vec<(Download, PathBuf)>> {
        if self.gateway.sealed {
            return Err(GatewayError::Sealed("Downloading"));
        }
        if self
            .gateway
            .locked
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(GatewayError::EnvironmentLocked);
        }
        check(
            scope.capabilities.contains(&Capability::Download),
            GatewayError::Denied("download requires the Download capability"),
        )?;
        check(
            !items.is_empty(),
            GatewayError::Invalid("no download items provided"),
        )?;

        let mut prepared = Vec::with_capacity(items.len());
        let mut seen_names = BTreeSet::new();
        let mut seen_paths = BTreeSet::new();
        for item in items {
            let parsed = url::Url::parse(&item.url).map_err(GatewayError::DownloadUrl)?;
            check(
                parsed.scheme() == "https"
                    && parsed.username().is_empty()
                    && parsed.password().is_none(),
                GatewayError::Invalid("downloads require credential-free HTTPS URLs"),
            )?;
            if let Some(hash) = &item.sha256 {
                check(
                    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                    GatewayError::Invalid("SHA-256 must contain 64 hexadecimal characters"),
                )?;
            }
            let file_name = match item.filename {
                Some(name) => name,
                None => parsed
                    .path_segments()
                    .and_then(|mut segments| segments.next_back())
                    .filter(|seg| !seg.is_empty())
                    .map(str::to_owned)
                    .ok_or(GatewayError::Invalid(
                        "could not infer filename from URL; specify `filename`",
                    ))?,
            };
            check(
                valid_filename(&file_name),
                GatewayError::Invalid("use a simple filename without directories"),
            )?;
            let (target_dir, auth_root, display_name) =
                self.resolve_destination(scope, item.destination.as_deref(), &file_name)?;
            let final_path = target_dir.join(&file_name);
            check(
                seen_names.insert(display_name.clone()),
                GatewayError::Conflict("duplicate download name in batch"),
            )?;
            check(
                seen_paths.insert(final_path.clone()),
                GatewayError::Conflict("duplicate destination path in batch"),
            )?;
            let download = Download {
                id: Id::new_v4(),
                name: display_name,
                source: parsed.origin().ascii_serialization(),
                received: 0,
                total: None,
                state: DownloadState::Queued,
                error: None,
                sha256: item.sha256,
                failure: None,
                joshua_instance: None,
                group: None,
                resumable: false,
                transport: a206_core::DownloadTransport::Http,
                peers: None,
            };
            prepared.push(PreparedItem {
                url: item.url,
                target_dir,
                file_name,
                final_path,
                auth_root: Arc::new(auth_root),
                download,
            });
        }

        // Validate destination existence and active-transfer conflicts under one
        // store lock, and persist every queued record before spawning any worker.
        {
            let mut store = self.gateway.lock()?;
            let previous = store.state.downloads.clone();
            for item in &prepared {
                if !overwrite {
                    check(
                        !item.final_path.exists(),
                        GatewayError::Conflict("destination already exists"),
                    )?;
                }
                check(
                    !store.state.downloads.iter().any(|d| {
                        d.name == item.download.name
                            && matches!(d.state, DownloadState::Running | DownloadState::Queued)
                    }),
                    GatewayError::Conflict("filename already has an active transfer"),
                )?;
            }
            for item in &prepared {
                store.state.downloads.push(item.download.clone());
            }
            if let Err(error) = store.persist_all(
                prepared
                    .iter()
                    .map(|item| EventKind::DownloadChanged(item.download.clone()))
                    .collect(),
            ) {
                store.state.downloads = previous;
                return Err(error.into());
            }
        }

        let mut results = Vec::with_capacity(prepared.len());
        let thread = scope.thread;
        for item in prepared {
            let token = tokio_util::sync::CancellationToken::new();
            self.gateway
                .downloads
                .lock()
                .map_err(poisoned("transfer"))?
                .insert(item.download.id, token.clone());
            let gateway = self.gateway.clone();
            let job = item.download.clone();
            let spawn_dir = item.target_dir;
            let spawn_name = item.file_name;
            let auth_root = item.auth_root;
            let url = item.url;
            tokio::spawn(async move {
                let recheck = |store: &crate::store::Store| -> Result<()> {
                    if gateway.sealed {
                        return Err(GatewayError::Sealed("Downloading"));
                    }
                    if gateway.locked.load(std::sync::atomic::Ordering::SeqCst) {
                        return Err(GatewayError::EnvironmentLocked);
                    }
                    let caps = crate::gateway::run::current_capabilities(store, thread)
                        .ok_or(GatewayError::Denied("conversation is no longer available"))?;
                    check(
                        caps.contains(&Capability::Download),
                        GatewayError::Denied("Download capability was revoked"),
                    )?;
                    let live_dir = std::fs::canonicalize(&spawn_dir)
                        .map_err(GatewayError::DownloadDirectory)?;
                    check(
                        live_dir.starts_with(auth_root.path()),
                        GatewayError::Denied("download destination escaped its authorized root"),
                    )?;
                    match auth_root.as_ref() {
                        DestinationRoot::GrantedFolder { root } => {
                            let active = crate::folders::current(
                                &store.state,
                                thread,
                                crate::provider::now(),
                            );
                            let protected = Protected::new(&store.root);
                            let still_allowed = active.iter().any(|grant| {
                                grant.write
                                    && live_dir.starts_with(&grant.path)
                                    && protected
                                        .folder(&grant.path)
                                        .is_ok_and(|canon| canon == grant.path && canon == *root)
                            });
                            check(
                                still_allowed,
                                GatewayError::Denied(
                                    "folder write grant was revoked before download completed",
                                ),
                            )?;
                        }
                        DestinationRoot::Workspace { root } => {
                            check(
                                caps.contains(&Capability::WriteWorkspace),
                                GatewayError::Denied("WriteWorkspace capability was revoked"),
                            )?;
                            let current_proj = store
                                .thread(thread)
                                .ok()
                                .and_then(|t| t.project)
                                .and_then(|pid| store.state.projects.iter().find(|p| p.id == pid))
                                .and_then(|p| std::fs::canonicalize(&p.root).ok());
                            check(
                                current_proj.as_deref() == Some(root.as_path()),
                                GatewayError::Denied(
                                    "conversation project changed before download completed",
                                ),
                            )?;
                        }
                        DestinationRoot::GatewayManaged(_) => {}
                    }
                    Ok(())
                };
                let work = async {
                    // Verify authority before opening any network request or temp file.
                    {
                        let store = gateway.lock()?;
                        recheck(&store)?;
                    }
                    let response = crate::network::public_get(&url).await?;
                    gateway
                        .transfer_response_with(
                            &job,
                            &spawn_dir,
                            &spawn_name,
                            overwrite,
                            Some(&recheck),
                            response,
                        )
                        .await
                };
                let result = tokio::select! {
                    result = work => result,
                    _ = token.cancelled() => Err(GatewayError::DownloadCancelled),
                };
                if let Err(error) = result {
                    let report = crate::error::report(&error).with_correlation(job.id);
                    let update = gateway.update_download(job.id, |d| {
                        if d.state != DownloadState::Cancelled {
                            d.state = DownloadState::Failed;
                            crate::error::record("download", &report);
                            d.fail(report);
                        }
                    });
                    if let Err(error) = update {
                        crate::error::handle("persist_download_failure", &error);
                    }
                }
                if let Ok(mut tokens) = gateway.downloads.lock() {
                    tokens.remove(&job.id);
                }
            });
            results.push((item.download, item.final_path));
        }
        Ok(results)
    }

    fn resolve_destination(
        &self,
        scope: &ToolScope,
        destination: Option<&str>,
        file_name: &str,
    ) -> Result<(PathBuf, DestinationRoot, String)> {
        let state_root = self.gateway.lock()?.root.clone();
        let protected = Protected::new(&state_root);
        let dest = destination.map(str::trim).filter(|s| !s.is_empty());

        let (auth_root, rel_sub) = match dest {
            None | Some("downloads") => {
                let base = state_root.join("downloads");
                std::fs::create_dir_all(&base).map_err(GatewayError::DownloadDirectory)?;
                let base = std::fs::canonicalize(&base).map_err(GatewayError::DownloadDirectory)?;
                (DestinationRoot::GatewayManaged(base), PathBuf::new())
            }
            Some(path) if path.starts_with("downloads/") => {
                let sub = &path["downloads/".len()..];
                let rel = clean_relative(sub)?;
                let base = state_root.join("downloads");
                std::fs::create_dir_all(&base).map_err(GatewayError::DownloadDirectory)?;
                let base = std::fs::canonicalize(&base).map_err(GatewayError::DownloadDirectory)?;
                (DestinationRoot::GatewayManaged(base), rel)
            }
            Some("models") => {
                let base = crate::joshua::models_directory()?;
                std::fs::create_dir_all(&base).map_err(GatewayError::DownloadDirectory)?;
                let base = std::fs::canonicalize(&base).map_err(GatewayError::DownloadDirectory)?;
                (DestinationRoot::GatewayManaged(base), PathBuf::new())
            }
            Some(path) if path.starts_with("models/") => {
                let sub = &path["models/".len()..];
                let rel = clean_relative(sub)?;
                let base = crate::joshua::models_directory()?;
                std::fs::create_dir_all(&base).map_err(GatewayError::DownloadDirectory)?;
                let base = std::fs::canonicalize(&base).map_err(GatewayError::DownloadDirectory)?;
                (DestinationRoot::GatewayManaged(base), rel)
            }
            Some(path) if path.starts_with('/') || path == "~" || path.starts_with("~/") => {
                let home = crate::folders::home();
                let expanded = crate::folders::absolute(path, home.as_deref())
                    .ok_or(GatewayError::Invalid("invalid destination path"))??;
                let active = {
                    let store = self.gateway.lock()?;
                    crate::folders::current(&store.state, scope.thread, crate::provider::now())
                };
                // Pick the matching active writable folder grant with longest canonical root.
                let mut best: Option<(PathBuf, PathBuf)> = None;
                for grant in active.iter().filter(|g| g.write) {
                    let Ok(canon_root) = protected.folder(&grant.path) else {
                        continue;
                    };
                    if canon_root != grant.path {
                        continue;
                    }
                    if let Ok(rel) = expanded.strip_prefix(&canon_root) {
                        let rel = clean_relative_path(rel)?;
                        let replace = best.as_ref().is_none_or(|(prev, _)| {
                            canon_root.components().count() > prev.components().count()
                        });
                        if replace {
                            best = Some((canon_root, rel));
                        }
                    }
                }
                let Some((canon_root, rel)) = best else {
                    return Err(GatewayError::Denied(
                        "destination requires an active writable folder grant",
                    ));
                };
                (DestinationRoot::GrantedFolder { root: canon_root }, rel)
            }
            Some(path) => {
                check(
                    scope.capabilities.contains(&Capability::WriteWorkspace),
                    GatewayError::Denied(
                        "downloading into the project requires the WriteWorkspace capability",
                    ),
                )?;
                let workspace = scope
                    .workspace
                    .as_deref()
                    .ok_or(GatewayError::Invalid("no project workspace is attached"))?;
                let canon_root = protected.folder(workspace)?;
                let rel = clean_relative(path)?;
                (DestinationRoot::Workspace { root: canon_root }, rel)
            }
        };

        let target_dir = ensure_safe_subdir(auth_root.path(), &rel_sub)?;
        let display_name = if rel_sub.as_os_str().is_empty() {
            file_name.to_owned()
        } else {
            format!("{}/{file_name}", rel_sub.to_string_lossy())
        };
        Ok((target_dir, auth_root, display_name))
    }
}

fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 200
        && !name.starts_with('.')
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn clean_relative(path: &str) -> Result<PathBuf> {
    check(
        !path.is_empty() && !path.contains('\0'),
        GatewayError::Invalid("invalid relative destination path"),
    )?;
    clean_relative_path(Path::new(path))
}

fn clean_relative_path(path: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => {
                return Err(GatewayError::Invalid(
                    "destination path may not escape its root",
                ));
            }
        }
    }
    Ok(clean)
}

/// Create `rel` beneath canonical `root` component by component, refusing symlinks.
fn ensure_safe_subdir(root: &Path, rel: &Path) -> Result<PathBuf> {
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let Component::Normal(part) = component else {
            return Err(GatewayError::Invalid(
                "destination path may not escape its root",
            ));
        };
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                check(
                    !meta.file_type().is_symlink() && meta.is_dir(),
                    GatewayError::Denied(
                        "download destination contains a symlink or non-directory",
                    ),
                )?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current).map_err(GatewayError::DownloadDirectory)?;
            }
            Err(error) => return Err(GatewayError::DownloadDirectory(error)),
        }
    }
    let resolved = std::fs::canonicalize(&current).map_err(GatewayError::DownloadDirectory)?;
    check(
        resolved.starts_with(root),
        GatewayError::Denied("download destination escaped its authorized root"),
    )?;
    Ok(resolved)
}
