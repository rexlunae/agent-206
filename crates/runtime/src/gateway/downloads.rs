//! Gateway-brokered downloads handle for agent tools (`DownloadHost`).
//!
//! Reuses the gateway's observable `Store::state.downloads` lifecycle,
//! `EventKind::DownloadChanged` events, cancellation map, SSRF-guarded
//! `network::public_get`, atomic `.part` staging, and optional SHA-256 checks.
use super::{Gateway, GatewayError, Result, poisoned};
use crate::{error::check, folders::Protected, tools::ToolScope};
use a206_core::{Capability, Download, DownloadState, EventKind, Id};
use std::path::{Component, Path, PathBuf};

/// What kind of root an authorized download destination resolved into.
enum DestinationRoot {
    /// Gateway downloads dir (`store.root/downloads`) or Joshua models dir (`~/models`).
    GatewayManaged(PathBuf),
    /// Conversation's project workspace (requires `WriteWorkspace`).
    Workspace { root: PathBuf },
    /// A user-granted writable folder for this conversation (re-checked at publish time).
    GrantedFolder { thread: Id, root: PathBuf },
}

impl DestinationRoot {
    fn path(&self) -> &Path {
        match self {
            Self::GatewayManaged(path)
            | Self::Workspace { root: path }
            | Self::GrantedFolder { root: path, .. } => path,
        }
    }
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
            matches!(
                download.state,
                DownloadState::Running | DownloadState::Queued
            ),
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

    /// Queue an observable gateway download on behalf of `scope` into an
    /// authorized destination.
    ///
    /// Returns `(download, resolved_path)` where `resolved_path` is the final
    /// destination path on disk.
    pub fn start_for_scope(
        &self,
        scope: &ToolScope,
        url: String,
        destination: Option<String>,
        filename: Option<String>,
        sha256: Option<String>,
        overwrite: bool,
    ) -> Result<(Download, PathBuf)> {
        check(
            scope.capabilities.contains(&Capability::Download),
            GatewayError::Denied("download requires the Download capability"),
        )?;
        let parsed = url::Url::parse(&url).map_err(GatewayError::DownloadUrl)?;
        check(
            parsed.scheme() == "https"
                && parsed.username().is_empty()
                && parsed.password().is_none(),
            GatewayError::Invalid("downloads require credential-free HTTPS URLs"),
        )?;
        if let Some(hash) = &sha256 {
            check(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                GatewayError::Invalid("SHA-256 must contain 64 hexadecimal characters"),
            )?;
        }
        let file_name = match filename {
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
            self.resolve_destination(scope, destination.as_deref(), &file_name)?;
        let final_path = target_dir.join(&file_name);
        let download = Download {
            id: Id::new_v4(),
            name: display_name,
            source: parsed.origin().ascii_serialization(),
            received: 0,
            total: None,
            state: DownloadState::Queued,
            error: None,
            sha256,
            failure: None,
            joshua_instance: None,
        };
        {
            let mut store = self.gateway.lock()?;
            if !overwrite {
                check(
                    !final_path.exists(),
                    GatewayError::Conflict("destination already exists"),
                )?;
            }
            check(
                !store.state.downloads.iter().any(|d| {
                    d.name == download.name
                        && matches!(d.state, DownloadState::Running | DownloadState::Queued)
                }),
                GatewayError::Conflict("filename already has an active transfer"),
            )?;
            store.state.downloads.push(download.clone());
            store.persist(Some(EventKind::DownloadChanged(download.clone())))?;
        }
        let token = tokio_util::sync::CancellationToken::new();
        self.gateway
            .downloads
            .lock()
            .map_err(poisoned("transfer"))?
            .insert(download.id, token.clone());
        let gateway = self.gateway.clone();
        let job = download.clone();
        let spawn_dir = target_dir.clone();
        let spawn_name = file_name.clone();
        tokio::spawn(async move {
            let recheck = |store: &crate::store::Store| -> Result<()> {
                let live_dir =
                    std::fs::canonicalize(&spawn_dir).map_err(GatewayError::DownloadDirectory)?;
                check(
                    live_dir.starts_with(auth_root.path()),
                    GatewayError::Denied("download destination escaped its authorized root"),
                )?;
                match &auth_root {
                    DestinationRoot::GrantedFolder { thread, .. } => {
                        let active =
                            crate::folders::current(&store.state, *thread, crate::provider::now());
                        let still_allowed = active
                            .iter()
                            .any(|grant| grant.write && live_dir.starts_with(&grant.path));
                        check(
                            still_allowed,
                            GatewayError::Denied(
                                "folder write grant was revoked before download completed",
                            ),
                        )?;
                    }
                    DestinationRoot::Workspace { .. } | DestinationRoot::GatewayManaged(_) => {}
                }
                Ok(())
            };
            let work = async {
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
        Ok((download, final_path))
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
                (
                    DestinationRoot::GrantedFolder {
                        thread: scope.thread,
                        root: canon_root,
                    },
                    rel,
                )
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
