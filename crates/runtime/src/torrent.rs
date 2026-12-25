//! Pure-Rust BitTorrent P2P transfer manager backed by `librqbit` for OpenFace
//! model downloads.
//!
//! Lazily starts a single `librqbit::Session` on first P2P download (never on
//! idle gateway startup), selects only the requested repository files (e.g. the
//! shards of one GGUF quantization plus `tokenizer.json`), supports Pause,
//! Resume, and Cancel, and verifies full SHA-256 digests before publishing into
//! the target model directory.
use a206_core::{ErrorKind, Id};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ListOnlyResponse, ManagedTorrent, Session,
    SessionOptions, api::TorrentIdOrHash,
};
type ManagedTorrentHandle = Arc<ManagedTorrent>;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::OnceCell;

#[derive(Debug, thiserror::Error)]
pub enum TorrentError {
    #[error("could not create BitTorrent staging directory")]
    StagingDir(#[source] std::io::Error),
    #[error("could not start BitTorrent session: {detail}")]
    SessionInit { detail: String },
    #[error("invalid BitTorrent metadata: {detail}")]
    InvalidMetadata { detail: String },
    #[error("requested file '{path}' was not found in the repository torrent")]
    MissingFileInTorrent { path: String },
    #[error("torrent entry path escapes staging directory")]
    UnsafeTorrentPath,
    #[error("could not start BitTorrent transfer: {detail}")]
    StartFailed { detail: String },
    #[error("could not pause BitTorrent transfer: {detail}")]
    PauseFailed { detail: String },
    #[error("could not resume BitTorrent transfer: {detail}")]
    ResumeFailed { detail: String },
    #[error("could not read downloaded torrent file")]
    Io(#[source] std::io::Error),
    #[error("downloaded file failed SHA-256 integrity verification")]
    IntegrityMismatch,
    #[error("BitTorrent transfer state lock poisoned")]
    Poisoned,
}

impl crate::error::Classified for TorrentError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::MissingFileInTorrent { .. } => ErrorKind::NotFound,
            Self::UnsafeTorrentPath | Self::InvalidMetadata { .. } => ErrorKind::InvalidRequest,
            Self::IntegrityMismatch => ErrorKind::Provider,
            Self::StagingDir(_)
            | Self::SessionInit { .. }
            | Self::StartFailed { .. }
            | Self::PauseFailed { .. }
            | Self::ResumeFailed { .. }
            | Self::Io(_)
            | Self::Poisoned => ErrorKind::Internal,
        })
    }
}

pub type Result<T, E = TorrentError> = std::result::Result<T, E>;

/// One matched file inside a parsed torrent.
#[derive(Debug, Clone)]
pub struct MatchedTorrentFile {
    /// Original repository path requested by the caller.
    pub repo_path: String,
    /// Index in `librqbit`'s `only_files` / `file_progress` arrays.
    pub file_index: usize,
    /// Safe relative path inside the torrent's output folder.
    pub relative_path: PathBuf,
    /// Expected length declared in torrent metainfo.
    pub length: u64,
}

/// Snapshot of live BitTorrent progress for a managed transfer.
#[derive(Debug, Clone)]
pub struct TorrentProgress {
    pub file_progress: Vec<u64>,
    pub live_peers: Option<u32>,
    pub finished: bool,
    pub error: Option<String>,
}

/// Handle to one active BitTorrent group transfer.
pub struct ActiveTorrentTransfer {
    pub torrent_id: usize,
    pub handle: ManagedTorrentHandle,
    pub output_dir: PathBuf,
    pub matched_files: Vec<MatchedTorrentFile>,
}

/// Gateway-owned lazy `librqbit` session and active transfer table.
pub struct TorrentManager {
    root: PathBuf,
    session: OnceCell<Arc<Session>>,
    active: Mutex<HashMap<Id, (usize, ManagedTorrentHandle, PathBuf)>>,
}

impl TorrentManager {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            session: OnceCell::new(),
            active: Mutex::new(HashMap::new()),
        }
    }

    async fn session(&self) -> Result<Arc<Session>> {
        self.session
            .get_or_try_init(|| async {
                std::fs::create_dir_all(&self.root).map_err(TorrentError::StagingDir)?;
                let options = SessionOptions {
                    fastresume: true,
                    disable_local_service_discovery: true,
                    ..SessionOptions::default()
                };
                Session::new_with_opts(self.root.clone(), options)
                    .await
                    .map_err(|error| TorrentError::SessionInit {
                        detail: error.to_string(),
                    })
            })
            .await
            .cloned()
    }

    /// Parse `torrent_bytes`, match `requested_paths` to torrent file indices,
    /// and start a selective P2P download into an isolated staging directory.
    pub async fn start_selective(
        &self,
        group_id: Id,
        torrent_bytes: Vec<u8>,
        requested_paths: &[String],
    ) -> Result<ActiveTorrentTransfer> {
        let session = self.session().await?;
        let list_resp = session
            .add_torrent(
                AddTorrent::from_bytes(torrent_bytes.clone()),
                Some(AddTorrentOptions {
                    list_only: true,
                    ..AddTorrentOptions::default()
                }),
            )
            .await
            .map_err(|error| TorrentError::InvalidMetadata {
                detail: error.to_string(),
            })?;
        let AddTorrentResponse::ListOnly(listed) = list_resp else {
            return Err(TorrentError::InvalidMetadata {
                detail: "unexpected torrent metadata response".to_owned(),
            });
        };
        let matched_files = match_torrent_files(&listed, requested_paths)?;
        let only_files: Vec<usize> = matched_files.iter().map(|f| f.file_index).collect();
        let output_dir = self.root.join(group_id.to_string());
        std::fs::create_dir_all(&output_dir).map_err(TorrentError::StagingDir)?;

        let added = session
            .add_torrent(
                AddTorrent::from_bytes(torrent_bytes),
                Some(AddTorrentOptions {
                    only_files: Some(only_files),
                    overwrite: true,
                    output_folder: Some(output_dir.to_string_lossy().into_owned()),
                    ..AddTorrentOptions::default()
                }),
            )
            .await
            .map_err(|error| TorrentError::StartFailed {
                detail: error.to_string(),
            })?;
        let (torrent_id, handle) = match added {
            AddTorrentResponse::Added(id, handle)
            | AddTorrentResponse::AlreadyManaged(id, handle) => (id, handle),
            AddTorrentResponse::ListOnly(_) => {
                return Err(TorrentError::StartFailed {
                    detail: "torrent was not added to session".to_owned(),
                });
            }
        };
        self.active
            .lock()
            .map_err(|_| TorrentError::Poisoned)?
            .insert(group_id, (torrent_id, handle.clone(), output_dir.clone()));

        Ok(ActiveTorrentTransfer {
            torrent_id,
            handle,
            output_dir,
            matched_files,
        })
    }

    /// Read live per-file byte progress, peer count, and completion state.
    pub fn progress(handle: &ManagedTorrentHandle) -> TorrentProgress {
        let stats = handle.stats();
        let live_peers = stats
            .live
            .as_ref()
            .map(|live| live.snapshot.peer_stats.live);
        TorrentProgress {
            file_progress: stats.file_progress,
            live_peers,
            finished: stats.finished,
            error: stats.error,
        }
    }

    /// Pause an active BitTorrent transfer, keeping verified pieces on disk.
    pub async fn pause(&self, group_id: Id) -> Result<bool> {
        let handle = self
            .active
            .lock()
            .map_err(|_| TorrentError::Poisoned)?
            .get(&group_id)
            .map(|(_, handle, _)| handle.clone());
        let Some(handle) = handle else {
            return Ok(false);
        };
        let session = self.session().await?;
        session
            .pause(&handle)
            .await
            .map_err(|error| TorrentError::PauseFailed {
                detail: error.to_string(),
            })?;
        Ok(true)
    }

    /// Resume a paused BitTorrent transfer.
    pub async fn resume(&self, group_id: Id) -> Result<bool> {
        let handle = self
            .active
            .lock()
            .map_err(|_| TorrentError::Poisoned)?
            .get(&group_id)
            .map(|(_, handle, _)| handle.clone());
        let Some(handle) = handle else {
            return Ok(false);
        };
        let session = self.session().await?;
        session
            .unpause(&handle)
            .await
            .map_err(|error| TorrentError::ResumeFailed {
                detail: error.to_string(),
            })?;
        Ok(true)
    }

    /// Remove a torrent from the session and clean up its staging directory.
    /// Returns `true` when any requested file deletion succeeded (or the staging
    /// directory is confirmed absent), and `false` if files remain on disk.
    pub async fn remove(&self, group_id: Id, delete_files: bool) -> bool {
        let entry = self
            .active
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&group_id));
        let output_dir = match entry {
            Some((torrent_id, _, output_dir)) => {
                if let Some(session) = self.session.get()
                    && let Err(error) = session
                        .delete(TorrentIdOrHash::Id(torrent_id), delete_files)
                        .await
                {
                    tracing::debug!(%group_id, %error, "could not delete torrent from session");
                }
                output_dir
            }
            None => self.root.join(group_id.to_string()),
        };
        if !delete_files {
            return true;
        }
        if std::fs::symlink_metadata(&output_dir).is_ok()
            && let Err(error) = std::fs::remove_dir_all(&output_dir)
        {
            tracing::debug!(%group_id, %error, "could not remove torrent staging directory");
        }
        std::fs::symlink_metadata(&output_dir).is_err()
    }

    /// Stop all active torrents on gateway shutdown.
    pub async fn shutdown(&self) {
        let ids: Vec<Id> = self
            .active
            .lock()
            .ok()
            .map(|map| map.keys().copied().collect())
            .unwrap_or_default();
        for id in ids {
            if let Err(error) = self.pause(id).await {
                tracing::debug!(%id, %error, "could not pause torrent on shutdown");
            }
        }
        if let Some(session) = self.session.get() {
            session.stop().await;
        }
    }
}

/// Match requested repository file paths against a parsed torrent's file table.
/// Handles both direct paths (`a/b.gguf`) and OpenFace's root folder wrapper
/// (`owner--repo@rev12/a/b.gguf`).
pub fn match_torrent_files(
    listed: &ListOnlyResponse,
    requested_paths: &[String],
) -> Result<Vec<MatchedTorrentFile>> {
    let entries: Vec<(usize, String, PathBuf, u64)> = listed
        .info
        .iter_file_details()
        .enumerate()
        .map(|(index, details)| {
            let rel = details.filename.to_pathbuf();
            if !is_safe_relative(&rel) {
                return Err(TorrentError::UnsafeTorrentPath);
            }
            let normalized = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            Ok((index, normalized, rel, details.len))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut matched = Vec::with_capacity(requested_paths.len());
    for wanted in requested_paths {
        let clean_wanted = wanted.trim_start_matches('/');
        let found = entries.iter().find(|(_, norm, _, _)| {
            norm == clean_wanted
                || norm
                    .split_once('/')
                    .is_some_and(|(_, tail)| tail == clean_wanted)
        });
        let Some((file_index, _, relative_path, length)) = found else {
            return Err(TorrentError::MissingFileInTorrent {
                path: wanted.clone(),
            });
        };
        matched.push(MatchedTorrentFile {
            repo_path: wanted.clone(),
            file_index: *file_index,
            relative_path: relative_path.clone(),
            length: *length,
        });
    }
    Ok(matched)
}

fn is_safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

/// Compute the SHA-256 hex digest of `path` and verify it against `expected`.
pub async fn verify_file_sha256(path: PathBuf, expected: String) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = std::fs::File::open(&path).map_err(TorrentError::Io)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 128 * 1024];
        loop {
            let n = file.read(&mut buf).map_err(TorrentError::Io)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let digest = format!("{:x}", hasher.finalize());
        if !digest.eq_ignore_ascii_case(&expected) {
            return Err(TorrentError::IntegrityMismatch);
        }
        Ok(digest)
    })
    .await
    .map_err(|_| TorrentError::Poisoned)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn verify_file_sha256_accepts_matching_and_rejects_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shard.gguf");
        std::fs::write(&path, b"gguf-test-payload").unwrap();
        let expected = format!("{:x}", Sha256::digest(b"gguf-test-payload"));

        let verified = verify_file_sha256(path.clone(), expected).await.unwrap();
        assert_eq!(verified.len(), 64);

        let wrong = "0".repeat(64);
        assert!(matches!(
            verify_file_sha256(path, wrong).await,
            Err(TorrentError::IntegrityMismatch)
        ));
    }

    #[test]
    fn is_safe_relative_blocks_traversal_and_absolute_paths() {
        assert!(is_safe_relative(Path::new("model/shard.gguf")));
        assert!(!is_safe_relative(Path::new("../escape.gguf")));
        assert!(!is_safe_relative(Path::new("/etc/passwd")));
        assert!(!is_safe_relative(Path::new("")));
    }
}
