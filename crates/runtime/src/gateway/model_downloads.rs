//! Resumable HTTP downloads (Pause/Resume via HTTP `Range`/`If-Range`),
//! multi-chunk split GGUF model downloads, and OpenFace BitTorrent P2P
//! transfers managed by the gateway.
use super::{
    Gateway, GatewayError, PublishRecheck, Result, fetch_tokenizer, model_folder, poisoned,
};
use crate::error::check;
use a206_core::{
    Download, DownloadGroup, DownloadState, DownloadTransport, EventKind, Id, JoshuaHost,
    ModelSource, Reply,
};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

const MAX_MODEL_DOWNLOAD_FILES: usize = 64;
const MAX_CONCURRENT_HTTP_SHARDS: usize = 2;
const WORKER_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

const INTENT_RUNNING: u8 = 0;
const INTENT_PAUSE: u8 = 1;
const INTENT_CANCEL: u8 = 2;

/// Ownership, intent, and completion handle for one background download worker.
/// Prevents a superseded worker from clobbering a replacement's `.part` file or
/// cancellation token when Resume arrives immediately after Pause.
pub(super) struct ActiveDownloadWorker {
    pub worker_id: Id,
    pub intent: Arc<AtomicU8>,
    pub done_rx: tokio::sync::watch::Receiver<bool>,
}

/// Signals `done_tx = true` on drop so waiters are always woken even on early exit.
struct WorkerDoneGuard(tokio::sync::watch::Sender<bool>);

impl Drop for WorkerDoneGuard {
    fn drop(&mut self) {
        // Unconditional state transition; receivers may already have dropped.
        self.0.send_replace(true);
    }
}

async fn wait_worker_exit(mut rx: tokio::sync::watch::Receiver<bool>) {
    match tokio::time::timeout(WORKER_EXIT_WAIT, rx.wait_for(|&done| done)).await {
        Ok(Ok(_)) => {}
        Ok(Err(_)) => {} // Sender dropped; worker already exited.
        Err(_) => {
            tracing::warn!("timed out waiting for download worker to exit");
        }
    }
}

/// Non-secret metadata retained in memory while a download is active or paused
/// so Pause, Resume, and Cancel can act cleanly on HTTP or BitTorrent transfers.
#[derive(Clone)]
pub(super) enum DownloadResumeSpec {
    Http {
        url: String,
        target_dir: PathBuf,
        file_name: String,
        overwrite: bool,
        validator: Option<String>,
        joshua: Option<JoshuaDownloadTarget>,
    },
    BitTorrent {
        torrent_key: Id,
        #[allow(dead_code)]
        joshua: JoshuaDownloadTarget,
    },
}

#[derive(Clone)]
pub(super) struct JoshuaDownloadTarget {
    pub instance_id: Id,
    pub folder: String,
    pub remote_ssh: Option<(String, String)>,
    pub tokenizer: Option<crate::hub::HubTokenizer>,
}

/// Deterministic `.part` staging path inside `target_dir` for one download ID.
pub(super) fn part_file_path(target_dir: &Path, file_name: &str, id: Id) -> PathBuf {
    let prefix_name = file_name.rsplit('/').next().unwrap_or(file_name);
    target_dir.join(format!("{prefix_name}.{id}.part"))
}

/// Returns true if `a` and `b` overlap (one is inside or equal to the other),
/// comparing canonicalized paths when they exist.
fn paths_overlap(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        if let Ok(c) = std::fs::canonicalize(p) {
            return c;
        }
        // Canonicalize the nearest existing ancestor when the leaf does not exist yet.
        let mut suffix = Vec::new();
        let mut cur = p;
        while let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
            let Some(parent) = cur.parent() else { break };
            if let Ok(mut base) = std::fs::canonicalize(parent) {
                for seg in suffix.into_iter().rev() {
                    base.push(seg);
                }
                return base;
            }
            cur = parent;
        }
        p.to_path_buf()
    };
    let a = norm(a);
    let b = norm(b);
    a.starts_with(&b) || b.starts_with(&a)
}

/// Extract a strong `ETag` or `Last-Modified` header suitable for `If-Range`.
fn response_validator(headers: &reqwest::header::HeaderMap) -> Option<String> {
    if let Some(etag) = headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.starts_with("W/"))
    {
        return Some(etag.to_owned());
    }
    headers
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Parse an HTTP `Content-Range` header (`bytes <start>-<end>/<total|*>`) or
/// unsatisfiable range (`bytes */<total>`).
pub(super) fn parse_content_range(header: &str) -> Option<(Option<u64>, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    if range_part.trim() == "*" {
        return Some((None, total));
    }
    let (start_str, end_str) = range_part.split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let end = end_str.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    Some((Some(start), total))
}

/// Open an existing regular file without following symlinks (`O_NOFOLLOW` on Unix).
fn open_std_file_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
    }
    let file = opts.open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "staging path is not a regular file",
        ));
    }
    Ok(file)
}

/// Open a `.part` staging file for write/resume without following symlinks
/// (`O_NOFOLLOW` on Unix), rejecting non-regular files (symlinks, FIFOs, dirs).
async fn open_part_file_nofollow(
    path: &Path,
    create: bool,
    truncate: bool,
) -> std::io::Result<tokio::fs::File> {
    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true);
    if create {
        opts.create(true);
    }
    if truncate {
        opts.truncate(true);
    }
    #[cfg(unix)]
    {
        opts.custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
    }
    let file = opts.open(path).await?;
    if !file.metadata().await?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "staging path is not a regular file",
        ));
    }
    Ok(file)
}

/// Return the byte length of an existing `.part` file without following symlinks.
fn existing_part_len_nofollow(path: &Path) -> Result<u64> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(GatewayError::Partial(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "staging path is a symlink or non-regular file",
                )));
            }
            Ok(meta.len())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(GatewayError::Partial(err)),
    }
}

/// Safely unlink a `.part` file without following symlinks.
/// Returns `true` when the path is confirmed absent.
fn remove_part_file_safe(path: &Path, id: Id, context: &str) -> bool {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_file()
        && let Err(err) = std::fs::remove_file(path)
    {
        tracing::debug!(%id, %err, context, "could not remove partial file");
        return false;
    }
    std::fs::symlink_metadata(path).is_err()
}

/// Atomically publish `src` to `dst`.
///
/// When `overwrite` is false, publication never replaces an existing file at
/// `dst`: it uses `hard_link` + unlink on the same filesystem, or copies into
/// a unique `NamedTempFile` in `dst`'s directory and calls `persist_noclobber`
/// across filesystems.
fn publish_file(src: &Path, dst: &Path, overwrite: bool) -> Result<()> {
    let dst_parent = dst.parent().unwrap_or_else(|| Path::new("."));
    if !overwrite {
        match std::fs::hard_link(src, dst) {
            Ok(()) => {
                if let Err(err) = std::fs::remove_file(src) {
                    tracing::debug!(%err, "could not unlink staged file after hard-link publish");
                }
                return Ok(());
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(GatewayError::Conflict("destination already exists"));
            }
            Err(link_err) => {
                tracing::debug!(%link_err, "hard-link publish fell back to temp-file persist_noclobber");
                let mut tmp =
                    tempfile::NamedTempFile::new_in(dst_parent).map_err(GatewayError::Publish)?;
                let mut src_file = open_std_file_nofollow(src).map_err(GatewayError::Publish)?;
                std::io::copy(&mut src_file, tmp.as_file_mut()).map_err(GatewayError::Publish)?;
                tmp.as_file().sync_all().map_err(GatewayError::Publish)?;
                match tmp.persist_noclobber(dst) {
                    Ok(_) => {
                        if let Err(err) = std::fs::remove_file(src) {
                            tracing::debug!(%err, "could not remove staged source after cross-device publish");
                        }
                        return Ok(());
                    }
                    Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {
                        return Err(GatewayError::Conflict("destination already exists"));
                    }
                    Err(err) => return Err(GatewayError::Publish(err.error)),
                }
            }
        }
    }

    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            tracing::debug!(%rename_err, "rename publish fell back to cross-device copy");
            let mut tmp =
                tempfile::NamedTempFile::new_in(dst_parent).map_err(GatewayError::Publish)?;
            let mut src_file = open_std_file_nofollow(src).map_err(GatewayError::Publish)?;
            std::io::copy(&mut src_file, tmp.as_file_mut()).map_err(GatewayError::Publish)?;
            tmp.as_file().sync_all().map_err(GatewayError::Publish)?;
            tmp.persist(dst)
                .map_err(|e| GatewayError::Publish(e.error))?;
            if let Err(err) = std::fs::remove_file(src) {
                tracing::debug!(%err, "could not remove staged source after cross-device copy");
            }
            Ok(())
        }
    }
}

/// Check whether `path` already exists locally and matches `expected_sha256`.
///
/// Returns `Ok(None)` if absent, `Ok(Some(len))` if present as a regular file
/// with matching SHA-256 (safe to reuse on split retry), or `Err(Conflict)` if
/// a symlink, non-regular file, or mismatched file occupies `path`.
async fn check_local_verified_shard(path: PathBuf, expected_sha256: String) -> Result<Option<u64>> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(GatewayError::Partial(err)),
        };
        if !meta.file_type().is_file() {
            return Err(GatewayError::Conflict("destination already exists"));
        }
        let mut file = open_std_file_nofollow(&path).map_err(GatewayError::Partial)?;
        let len = file.metadata().map_err(GatewayError::Partial)?.len();
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).map_err(GatewayError::Partial)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let actual = format!("{:x}", hasher.finalize());
        if actual.eq_ignore_ascii_case(&expected_sha256) {
            Ok(Some(len))
        } else {
            Err(GatewayError::Conflict("destination already exists"))
        }
    })
    .await?
}

/// Check whether a target shard already exists (locally or over SSH) with a
/// verified matching SHA-256 digest so a split-model retry can safely reuse it.
async fn check_existing_verified_shard(
    dir: &Path,
    remote_ssh: Option<&(String, String)>,
    folder: &str,
    file_name: &str,
    expected_sha256: &str,
    expected_size: u64,
) -> Result<Option<u64>> {
    if let Some((endpoint, remote_dir)) = remote_ssh {
        match crate::joshua::remote_file_sha256(endpoint, remote_dir, folder, file_name).await? {
            None => Ok(None),
            Some(sha) if sha.eq_ignore_ascii_case(expected_sha256) => Ok(Some(expected_size)),
            Some(_) => Err(GatewayError::Conflict("destination already exists")),
        }
    } else {
        check_local_verified_shard(dir.join(file_name), expected_sha256.to_owned()).await
    }
}

/// Compute SHA-256 of the first `len` bytes of an existing `.part` file without
/// following symlinks.
async fn hash_existing_prefix(path: PathBuf, len: u64) -> Result<Sha256> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = open_std_file_nofollow(&path).map_err(GatewayError::Partial)?;
        let mut hasher = Sha256::new();
        let mut remaining = len;
        let mut buf = [0u8; 64 * 1024];
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = file.read(&mut buf[..want]).map_err(GatewayError::Partial)?;
            if n == 0 {
                return Err(GatewayError::Length {
                    expected: len,
                    received: len - remaining,
                });
            }
            hasher.update(&buf[..n]);
            remaining -= n as u64;
        }
        Ok(hasher)
    })
    .await?
}

impl Gateway {
    /// Signal the active worker for `id` with `intent` (`INTENT_PAUSE` or
    /// `INTENT_CANCEL`), cancel its token, and return its exit receiver so the
    /// caller can await completion outside locks.
    fn signal_download_worker(
        &self,
        id: Id,
        intent: u8,
    ) -> Result<Option<tokio::sync::watch::Receiver<bool>>> {
        let done_rx = {
            let workers = self
                .download_workers
                .lock()
                .map_err(poisoned("download workers"))?;
            workers.get(&id).map(|w| {
                w.intent.store(intent, Ordering::SeqCst);
                w.done_rx.clone()
            })
        };
        if let Some(token) = self
            .downloads
            .lock()
            .map_err(poisoned("transfer"))?
            .get(&id)
        {
            token.cancel();
        }
        Ok(done_rx)
    }

    /// Wait (bounded) for any currently registered worker for `id` to finish
    /// flushing and exit.
    async fn await_download_worker(&self, id: Id) {
        let done_rx = self
            .download_workers
            .lock()
            .ok()
            .and_then(|workers| workers.get(&id).map(|w| w.done_rx.clone()));
        if let Some(rx) = done_rx {
            wait_worker_exit(rx).await;
        }
    }

    /// Pause a running or queued resumable download, preserving partial bytes on disk.
    pub(super) async fn pause_download(&self, id: Id) -> Result<Reply> {
        let spec = {
            self.download_resume
                .lock()
                .map_err(poisoned("download resume"))?
                .get(&id)
                .cloned()
        };
        if let Some(DownloadResumeSpec::BitTorrent { torrent_key, .. }) = spec {
            let group_id = {
                let store = self.lock()?;
                store
                    .state
                    .downloads
                    .iter()
                    .find(|d| d.id == id)
                    .ok_or(GatewayError::NotFound("download not found"))?
                    .group_id()
            };
            if let Some(gid) = group_id {
                return self.pause_download_group(gid).await;
            }
            let updated = {
                let mut store = self.lock()?;
                let download = store
                    .state
                    .downloads
                    .iter_mut()
                    .find(|d| d.id == id)
                    .ok_or(GatewayError::NotFound("download not found"))?;
                check(
                    download.state.is_active(),
                    GatewayError::Conflict("download is not active"),
                )?;
                download.state = DownloadState::Paused;
                let event = download.clone();
                store.persist(Some(EventKind::DownloadChanged(event.clone())))?;
                event
            };
            self.torrents.pause(torrent_key).await?;
            return Ok(Reply::Download(updated));
        }

        let updated = {
            let mut store = self.lock()?;
            let download = store
                .state
                .downloads
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or(GatewayError::NotFound("download not found"))?;
            check(
                download.resumable && spec.is_some(),
                GatewayError::Conflict("this download cannot be paused"),
            )?;
            check(
                download.state.is_active(),
                GatewayError::Conflict("download is not active"),
            )?;
            download.state = DownloadState::Paused;
            let event = download.clone();
            store.persist(Some(EventKind::DownloadChanged(event.clone())))?;
            event
        };
        if let Some(rx) = self.signal_download_worker(id, INTENT_PAUSE)? {
            wait_worker_exit(rx).await;
        }
        Ok(Reply::Download(updated))
    }

    /// Resume a paused download from its preserved partial data.
    pub(super) async fn resume_download(&self, id: Id) -> Result<Reply> {
        if self.sealed {
            return Err(GatewayError::Sealed("Downloading"));
        }
        let spec = {
            self.download_resume
                .lock()
                .map_err(poisoned("download resume"))?
                .get(&id)
                .cloned()
        }
        .ok_or(GatewayError::Conflict(
            "this download has no resumable transfer state",
        ))?;

        match spec {
            DownloadResumeSpec::BitTorrent { torrent_key, .. } => {
                let group_id = {
                    let store = self.lock()?;
                    store
                        .state
                        .downloads
                        .iter()
                        .find(|d| d.id == id)
                        .ok_or(GatewayError::NotFound("download not found"))?
                        .group_id()
                };
                if let Some(gid) = group_id {
                    return self.resume_download_group(gid).await;
                }
                let updated = {
                    let mut store = self.lock()?;
                    let download = store
                        .state
                        .downloads
                        .iter_mut()
                        .find(|d| d.id == id)
                        .ok_or(GatewayError::NotFound("download not found"))?;
                    check(
                        download.state == DownloadState::Paused,
                        GatewayError::Conflict("download is not paused"),
                    )?;
                    download.state = DownloadState::Running;
                    let event = download.clone();
                    store.persist(Some(EventKind::DownloadChanged(event.clone())))?;
                    event
                };
                self.torrents.resume(torrent_key).await?;
                Ok(Reply::Download(updated))
            }
            DownloadResumeSpec::Http {
                url,
                target_dir,
                file_name,
                overwrite,
                joshua,
                ..
            } => {
                // Wait for any pausing worker to finish flushing before spawning its replacement.
                self.await_download_worker(id).await;
                let download = {
                    let mut store = self.lock()?;
                    let download = store
                        .state
                        .downloads
                        .iter_mut()
                        .find(|d| d.id == id)
                        .ok_or(GatewayError::NotFound("download not found"))?;
                    check(
                        download.state == DownloadState::Paused,
                        GatewayError::Conflict("download is not paused"),
                    )?;
                    download.state = DownloadState::Queued;
                    download.error = None;
                    download.failure = None;
                    let event = download.clone();
                    store.persist(Some(EventKind::DownloadChanged(event.clone())))?;
                    event
                };
                self.spawn_resumable_http_worker(
                    download.clone(),
                    url,
                    target_dir,
                    file_name,
                    overwrite,
                    joshua,
                    None,
                )?;
                Ok(Reply::Download(download))
            }
        }
    }

    /// Cancel a queued, running, or paused download and clean up partial files.
    pub(super) async fn cancel_download(&self, id: Id) -> Result<Reply> {
        let (group_id, spec) = {
            let mut store = self.lock()?;
            let download = store
                .state
                .downloads
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or(GatewayError::NotFound("download not found"))?;
            check(
                download.state.is_incomplete(),
                GatewayError::Conflict("download is no longer active"),
            )?;
            download.state = DownloadState::Cancelled;
            let group_id = download.group_id();
            let event = download.clone();
            store.persist(Some(EventKind::DownloadChanged(event)))?;
            let spec = self
                .download_resume
                .lock()
                .map_err(poisoned("download resume"))?
                .remove(&id);
            (group_id, spec)
        };
        if let Some(rx) = self.signal_download_worker(id, INTENT_CANCEL)? {
            wait_worker_exit(rx).await;
        }
        match spec {
            Some(DownloadResumeSpec::Http {
                target_dir,
                file_name,
                ..
            }) => {
                let part = part_file_path(&target_dir, &file_name, id);
                if remove_part_file_safe(&part, id, "cancel_download")
                    && let Ok(store) = self.lock()
                {
                    store.clear_download_staging(id);
                }
            }
            Some(DownloadResumeSpec::BitTorrent { torrent_key, .. }) => {
                // Only tear down a shared torrent if no other incomplete shards remain.
                let others_incomplete = group_id.is_some_and(|gid| {
                    self.lock().is_ok_and(|store| {
                        store
                            .state
                            .downloads
                            .iter()
                            .any(|d| d.group_id() == Some(gid) && d.state.is_incomplete())
                    })
                });
                if !others_incomplete
                    && self.torrents.remove(torrent_key, true).await
                    && let Ok(store) = self.lock()
                {
                    store.clear_download_staging(torrent_key);
                }
            }
            None => {}
        }
        Ok(Reply::Ok)
    }

    /// Pause every active download in `group_id`.
    pub(super) async fn pause_download_group(&self, group_id: Id) -> Result<Reply> {
        let (ids, torrent_key) = {
            let mut store = self.lock()?;
            let mut ids = Vec::new();
            let mut events = Vec::new();
            for d in &mut store.state.downloads {
                if d.group_id() == Some(group_id) && d.state.is_active() && d.resumable {
                    d.state = DownloadState::Paused;
                    ids.push(d.id);
                    events.push(EventKind::DownloadChanged(d.clone()));
                }
            }
            check(
                !ids.is_empty(),
                GatewayError::Conflict("no active resumable downloads in this group"),
            )?;
            store.persist_all(events)?;
            let torrent_key = {
                let specs = self
                    .download_resume
                    .lock()
                    .map_err(poisoned("download resume"))?;
                ids.iter().find_map(|id| match specs.get(id) {
                    Some(DownloadResumeSpec::BitTorrent { torrent_key, .. }) => Some(*torrent_key),
                    _ => None,
                })
            };
            (ids, torrent_key)
        };
        if let Some(key) = torrent_key {
            self.torrents.pause(key).await?;
        } else {
            let mut waiters = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(rx) = self.signal_download_worker(id, INTENT_PAUSE)? {
                    waiters.push(rx);
                }
            }
            for rx in waiters {
                wait_worker_exit(rx).await;
            }
        }
        Ok(Reply::Ok)
    }

    /// Resume every paused download in `group_id`.
    pub(super) async fn resume_download_group(&self, group_id: Id) -> Result<Reply> {
        if self.sealed {
            return Err(GatewayError::Sealed("Downloading"));
        }
        let paused_ids: Vec<Id> = {
            let store = self.lock()?;
            store
                .state
                .downloads
                .iter()
                .filter(|d| d.group_id() == Some(group_id) && d.state == DownloadState::Paused)
                .map(|d| d.id)
                .collect()
        };
        check(
            !paused_ids.is_empty(),
            GatewayError::Conflict("no paused downloads in this group"),
        )?;

        let torrent_key = {
            let specs = self
                .download_resume
                .lock()
                .map_err(poisoned("download resume"))?;
            paused_ids.iter().find_map(|id| match specs.get(id) {
                Some(DownloadResumeSpec::BitTorrent { torrent_key, .. }) => Some(*torrent_key),
                _ => None,
            })
        };
        if let Some(key) = torrent_key {
            {
                let mut store = self.lock()?;
                let mut events = Vec::new();
                for d in &mut store.state.downloads {
                    if d.group_id() == Some(group_id) && d.state == DownloadState::Paused {
                        d.state = DownloadState::Running;
                        events.push(EventKind::DownloadChanged(d.clone()));
                    }
                }
                store.persist_all(events)?;
            }
            self.torrents.resume(key).await?;
            return Ok(Reply::Ok);
        }

        let limiter = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HTTP_SHARDS));
        for id in paused_ids {
            self.await_download_worker(id).await;
            let spec = {
                self.download_resume
                    .lock()
                    .map_err(poisoned("download resume"))?
                    .get(&id)
                    .cloned()
            };
            if let Some(DownloadResumeSpec::Http {
                url,
                target_dir,
                file_name,
                overwrite,
                joshua,
                ..
            }) = spec
            {
                let download = {
                    let mut store = self.lock()?;
                    let Some(d) = store.state.downloads.iter_mut().find(|d| d.id == id) else {
                        continue;
                    };
                    if d.state != DownloadState::Paused {
                        continue;
                    }
                    d.state = DownloadState::Queued;
                    d.error = None;
                    d.failure = None;
                    let event = d.clone();
                    store.persist(Some(EventKind::DownloadChanged(event.clone())))?;
                    event
                };
                self.spawn_resumable_http_worker(
                    download,
                    url,
                    target_dir,
                    file_name,
                    overwrite,
                    joshua,
                    Some(limiter.clone()),
                )?;
            }
        }
        Ok(Reply::Ok)
    }

    /// Cancel every incomplete download in `group_id` and remove all staged data.
    pub(super) async fn cancel_download_group(&self, group_id: Id) -> Result<Reply> {
        let (cancelled_ids, specs) = {
            let mut store = self.lock()?;
            let mut ids = Vec::new();
            let mut events = Vec::new();
            for d in &mut store.state.downloads {
                if d.group_id() == Some(group_id) && d.state.is_incomplete() {
                    d.state = DownloadState::Cancelled;
                    ids.push(d.id);
                    events.push(EventKind::DownloadChanged(d.clone()));
                }
            }
            check(
                !ids.is_empty(),
                GatewayError::Conflict("no active or paused downloads in this group"),
            )?;
            store.persist_all(events)?;
            let mut resume_map = self
                .download_resume
                .lock()
                .map_err(poisoned("download resume"))?;
            let specs: Vec<(Id, DownloadResumeSpec)> = ids
                .iter()
                .filter_map(|id| resume_map.remove(id).map(|s| (*id, s)))
                .collect();
            (ids, specs)
        };
        let mut waiters = Vec::with_capacity(cancelled_ids.len());
        for id in &cancelled_ids {
            if let Some(rx) = self.signal_download_worker(*id, INTENT_CANCEL)? {
                waiters.push(rx);
            }
        }
        for rx in waiters {
            wait_worker_exit(rx).await;
        }
        let mut removed_torrent = None;
        for (id, spec) in specs {
            match spec {
                DownloadResumeSpec::Http {
                    target_dir,
                    file_name,
                    ..
                } => {
                    let part = part_file_path(&target_dir, &file_name, id);
                    if remove_part_file_safe(&part, id, "cancel_download_group")
                        && let Ok(store) = self.lock()
                    {
                        store.clear_download_staging(id);
                    }
                }
                DownloadResumeSpec::BitTorrent { torrent_key, .. } => {
                    removed_torrent = Some(torrent_key);
                }
            }
        }
        if let Some(key) = removed_torrent
            && self.torrents.remove(key, true).await
            && let Ok(store) = self.lock()
        {
            store.clear_download_staging(key);
        }
        Ok(Reply::Ok)
    }

    /// Download one or more GGUF files (e.g. a single file or all shards of a
    /// split model) from Hugging Face (HTTPS) or OpenFace (BitTorrent P2P) into
    /// a Joshua instance's model directory.
    pub(super) async fn download_model_files(
        &self,
        instance_id: Id,
        source: ModelSource,
        repo_id: String,
        file_paths: Vec<String>,
        group_label: Option<String>,
        mirror: Option<String>,
    ) -> Result<Reply> {
        if self.sealed {
            return Err(GatewayError::Sealed("Downloading"));
        }
        check(
            !file_paths.is_empty() && file_paths.len() <= MAX_MODEL_DOWNLOAD_FILES,
            GatewayError::Invalid("specify between 1 and 64 model files to download"),
        )?;
        let instance_config = {
            let store = self.lock()?;
            store
                .state
                .joshua_instance(instance_id)
                .ok_or(crate::joshua::JoshuaError::NotFound)?
                .config
                .clone()
        };

        match source {
            ModelSource::HuggingFace => {
                self.download_hf_model_files(
                    instance_id,
                    instance_config,
                    repo_id,
                    file_paths,
                    group_label,
                )
                .await
            }
            ModelSource::OpenFace => {
                self.download_openface_model_files(
                    instance_id,
                    instance_config,
                    repo_id,
                    file_paths,
                    group_label,
                    mirror,
                )
                .await
            }
        }
    }

    async fn download_hf_model_files(
        &self,
        instance_id: Id,
        instance_config: a206_core::JoshuaInstanceConfig,
        repo_id: String,
        file_paths: Vec<String>,
        group_label: Option<String>,
    ) -> Result<Reply> {
        let hub = crate::hub::HubClient::default_hub()?;
        let all_files = hub.list_gguf_files(&repo_id).await?;
        let mut selected = Vec::with_capacity(file_paths.len());
        let mut seen = std::collections::BTreeSet::new();
        for path in file_paths {
            check(
                seen.insert(path.clone()),
                GatewayError::Conflict("duplicate file path in download request"),
            )?;
            let file = all_files
                .iter()
                .find(|f| f.path == path)
                .cloned()
                .ok_or_else(|| crate::hub::HubError::InvalidFilePath { path: path.clone() })?;
            let parsed = url::Url::parse(&file.download_url).map_err(GatewayError::DownloadUrl)?;
            check(
                parsed.scheme() == "https"
                    && parsed.username().is_empty()
                    && parsed.password().is_none(),
                GatewayError::Invalid("downloads require credential-free HTTPS URLs"),
            )?;
            if file.sha256.is_none() {
                return Err(crate::hub::HubError::MissingDigest { path: file.path }.into());
            }
            selected.push((file, parsed.origin().ascii_serialization()));
        }

        let first_path = &selected[0].0.path;
        let folder = crate::joshua::hub_model_folder(&repo_id, first_path).ok_or_else(|| {
            crate::hub::HubError::InvalidRepoId {
                repo: repo_id.clone(),
            }
        })?;
        // Ensure all shards map into the same target subdirectory so split GGUF
        // parts always land beside one another and beside tokenizer.json.
        for (file, _) in &selected[1..] {
            let part_folder =
                crate::joshua::hub_model_folder(&repo_id, &file.path).ok_or_else(|| {
                    crate::hub::HubError::InvalidRepoId {
                        repo: repo_id.clone(),
                    }
                })?;
            check(
                part_folder == folder,
                GatewayError::Invalid("all files in a model download group must share one folder"),
            )?;
        }

        let tokenizer = hub.find_tokenizer(&repo_id, first_path).await?;
        if tokenizer.is_none() {
            tracing::warn!(repo = %repo_id, "no tokenizer.json found for this model or its base model");
        }

        let (target_dir, remote_ssh) = {
            let store = self.lock()?;
            match &instance_config.host {
                JoshuaHost::Local => {
                    let local_root =
                        crate::joshua::resolve_local_models_dir(&instance_config.models_dir)?;
                    let torrent_staging = store.root.join("openface-torrents");
                    check(
                        !paths_overlap(&local_root.join(&folder), &torrent_staging),
                        GatewayError::Invalid(
                            "Joshua model destination cannot overlap the gateway OpenFace staging directory",
                        ),
                    )?;
                    (model_folder(&local_root, &folder)?, None)
                }
                JoshuaHost::Ssh { endpoint, .. } => {
                    let staging = store.root.join("joshua-staging");
                    std::fs::create_dir_all(&staging).map_err(GatewayError::DownloadDirectory)?;
                    (
                        staging,
                        Some((endpoint.clone(), instance_config.models_dir.clone())),
                    )
                }
            }
        };

        let multi = selected.len() > 1;
        let group_id = multi.then(Id::new_v4);
        let group_label = if multi {
            group_label
                .or_else(|| {
                    a206_core::parse_gguf_split(first_path).map(|s| {
                        format!(
                            "{}.gguf",
                            s.group_key.rsplit('/').next().unwrap_or(&s.group_key)
                        )
                    })
                })
                .unwrap_or_else(|| repo_id.clone())
        } else {
            String::new()
        };
        let part_total = selected.len() as u16;

        let mut all_downloads = Vec::with_capacity(selected.len());
        let mut to_download = Vec::with_capacity(selected.len());
        for (idx, (file, origin)) in selected.into_iter().enumerate() {
            let file_name = Path::new(&file.path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .ok_or_else(|| crate::hub::HubError::InvalidFilePath {
                    path: file.path.clone(),
                })?;
            let expected_sha =
                file.sha256
                    .clone()
                    .ok_or_else(|| crate::hub::HubError::MissingDigest {
                        path: file.path.clone(),
                    })?;
            // On split retries, safely reuse already-present shards whose SHA-256
            // matches the manifest; still reject mismatched or unrelated files.
            let verified_existing = check_existing_verified_shard(
                &target_dir,
                remote_ssh.as_ref(),
                &folder,
                &file_name,
                &expected_sha,
                file.size_bytes,
            )
            .await?;
            let (state, received, total) = match verified_existing {
                Some(len) => (DownloadState::Complete, len, Some(len)),
                None => (
                    DownloadState::Queued,
                    0,
                    (file.size_bytes > 0).then_some(file.size_bytes),
                ),
            };
            let download = Download {
                id: Id::new_v4(),
                name: file_name.clone(),
                source: origin,
                received,
                total,
                state,
                error: None,
                sha256: Some(expected_sha),
                failure: None,
                joshua_instance: Some(instance_id),
                group: group_id.map(|id| {
                    Box::new(DownloadGroup {
                        id,
                        label: group_label.clone(),
                        part_index: (idx + 1) as u16,
                        part_total,
                    })
                }),
                resumable: true,
                transport: DownloadTransport::Http,
                peers: None,
            };
            if download.state == DownloadState::Queued {
                to_download.push((download.clone(), file.download_url, file_name));
            }
            all_downloads.push(download);
        }
        check(
            !to_download.is_empty(),
            GatewayError::Conflict("destination already exists"),
        )?;

        {
            let mut store = self.lock()?;
            for (download, _, _) in &to_download {
                check(
                    !store
                        .state
                        .downloads
                        .iter()
                        .any(|d| d.name == download.name && d.state.is_incomplete()),
                    GatewayError::Conflict("filename already has an active or paused transfer"),
                )?;
            }
            let previous = store.state.downloads.clone();
            for download in &all_downloads {
                store.state.downloads.push(download.clone());
            }
            let events = all_downloads
                .iter()
                .map(|d| EventKind::DownloadChanged(d.clone()))
                .collect();
            if let Err(error) = store.persist_all(events) {
                store.state.downloads = previous;
                return Err(error.into());
            }
            for (download, _, file_name) in &to_download {
                store.record_download_staging(
                    download.id,
                    &part_file_path(&target_dir, file_name, download.id),
                );
            }
        }

        let limiter =
            multi.then(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HTTP_SHARDS)));
        let first_download = to_download[0].0.clone();
        for (idx, (download, url, file_name)) in to_download.into_iter().enumerate() {
            let joshua = JoshuaDownloadTarget {
                instance_id,
                folder: folder.clone(),
                remote_ssh: remote_ssh.clone(),
                // Fetch tokenizer once on the first queued shard.
                tokenizer: (idx == 0).then(|| tokenizer.clone()).flatten(),
            };
            self.download_resume
                .lock()
                .map_err(poisoned("download resume"))?
                .insert(
                    download.id,
                    DownloadResumeSpec::Http {
                        url: url.clone(),
                        target_dir: target_dir.clone(),
                        file_name: file_name.clone(),
                        overwrite: false,
                        validator: None,
                        joshua: Some(joshua.clone()),
                    },
                );
            self.spawn_resumable_http_worker(
                download,
                url,
                target_dir.clone(),
                file_name,
                false,
                Some(joshua),
                limiter.clone(),
            )?;
        }

        if multi {
            Ok(Reply::Ok)
        } else {
            Ok(Reply::Download(first_download))
        }
    }

    async fn download_openface_model_files(
        &self,
        instance_id: Id,
        instance_config: a206_core::JoshuaInstanceConfig,
        repo_id: String,
        file_paths: Vec<String>,
        group_label: Option<String>,
        mirror: Option<String>,
    ) -> Result<Reply> {
        let client = crate::openface::OpenFaceClient::for_mirror(mirror.as_deref())?;
        let repo = client.get_repo(&repo_id).await?;
        let mut selected = Vec::with_capacity(file_paths.len());
        let mut seen = std::collections::BTreeSet::new();
        for path in file_paths {
            check(
                seen.insert(path.clone()),
                GatewayError::Conflict("duplicate file path in download request"),
            )?;
            let file = repo
                .gguf_files
                .iter()
                .find(|f| f.path == path)
                .cloned()
                .ok_or_else(|| crate::hub::HubError::InvalidFilePath { path: path.clone() })?;
            if file.sha256.is_none() {
                return Err(crate::hub::HubError::MissingDigest { path: file.path }.into());
            }
            selected.push(file);
        }

        // If the OpenFace manifest advertises a tokenizer, require a valid digest
        // before starting so we never install an unverified or broken tokenizer.
        let required_tokenizer = match repo.tokenizer_file {
            Some(tok) => {
                let sha =
                    tok.sha256
                        .clone()
                        .ok_or_else(|| crate::hub::HubError::MissingDigest {
                            path: tok.path.clone(),
                        })?;
                Some((tok.path, tok.size_bytes, sha))
            }
            None => None,
        };

        let first_path = &selected[0].path;
        let folder = crate::joshua::hub_model_folder(&repo_id, first_path).ok_or_else(|| {
            crate::hub::HubError::InvalidRepoId {
                repo: repo_id.clone(),
            }
        })?;
        for file in &selected[1..] {
            let part_folder =
                crate::joshua::hub_model_folder(&repo_id, &file.path).ok_or_else(|| {
                    crate::hub::HubError::InvalidRepoId {
                        repo: repo_id.clone(),
                    }
                })?;
            check(
                part_folder == folder,
                GatewayError::Invalid("all files in a model download group must share one folder"),
            )?;
        }

        let (target_dir, remote_ssh) = {
            let store = self.lock()?;
            match &instance_config.host {
                JoshuaHost::Local => {
                    let local_root =
                        crate::joshua::resolve_local_models_dir(&instance_config.models_dir)?;
                    let torrent_staging = store.root.join("openface-torrents");
                    // OpenFace stages live `.gguf` files inside `openface-torrents/<id>/`,
                    // so keep Joshua's entire local model scan root clear of it.
                    check(
                        !paths_overlap(&local_root, &torrent_staging),
                        GatewayError::Invalid(
                            "Joshua models directory cannot overlap the gateway OpenFace staging directory",
                        ),
                    )?;
                    (model_folder(&local_root, &folder)?, None)
                }
                JoshuaHost::Ssh { endpoint, .. } => {
                    let staging = store.root.join("joshua-staging");
                    std::fs::create_dir_all(&staging).map_err(GatewayError::DownloadDirectory)?;
                    (
                        staging,
                        Some((endpoint.clone(), instance_config.models_dir.clone())),
                    )
                }
            }
        };

        let need_tokenizer = match &required_tokenizer {
            Some((tok_path, tok_size, tok_sha)) => {
                let existing = check_existing_verified_shard(
                    &target_dir,
                    remote_ssh.as_ref(),
                    &folder,
                    crate::joshua::TOKENIZER_FILE,
                    tok_sha,
                    *tok_size,
                )
                .await?;
                if existing.is_some() {
                    None
                } else {
                    Some((tok_path.clone(), tok_sha.clone()))
                }
            }
            None => None,
        };

        let multi = selected.len() > 1;
        let group_id = multi.then(Id::new_v4);
        let group_label = if multi {
            group_label
                .or_else(|| {
                    a206_core::parse_gguf_split(first_path).map(|s| {
                        format!(
                            "{}.gguf",
                            s.group_key.rsplit('/').next().unwrap_or(&s.group_key)
                        )
                    })
                })
                .unwrap_or_else(|| repo_id.clone())
        } else {
            String::new()
        };
        let part_total = selected.len() as u16;

        let mut all_downloads = Vec::with_capacity(selected.len());
        let mut prepared = Vec::with_capacity(selected.len());
        for (idx, file) in selected.into_iter().enumerate() {
            let file_name = Path::new(&file.path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .ok_or_else(|| crate::hub::HubError::InvalidFilePath {
                    path: file.path.clone(),
                })?;
            let expected_sha =
                file.sha256
                    .clone()
                    .ok_or_else(|| crate::hub::HubError::MissingDigest {
                        path: file.path.clone(),
                    })?;
            let verified_existing = check_existing_verified_shard(
                &target_dir,
                remote_ssh.as_ref(),
                &folder,
                &file_name,
                &expected_sha,
                file.size_bytes,
            )
            .await?;
            let (state, received, total, peers) = match verified_existing {
                Some(len) => (DownloadState::Complete, len, Some(len), None),
                None => (
                    DownloadState::Queued,
                    0,
                    (file.size_bytes > 0).then_some(file.size_bytes),
                    Some(0),
                ),
            };
            let download = Download {
                id: Id::new_v4(),
                name: file_name.clone(),
                source: client.origin_str(),
                received,
                total,
                state,
                error: None,
                sha256: Some(expected_sha),
                failure: None,
                joshua_instance: Some(instance_id),
                group: group_id.map(|id| {
                    Box::new(DownloadGroup {
                        id,
                        label: group_label.clone(),
                        part_index: (idx + 1) as u16,
                        part_total,
                    })
                }),
                resumable: true,
                transport: DownloadTransport::BitTorrent,
                peers,
            };
            if download.state == DownloadState::Queued {
                let shard_token = tokio_util::sync::CancellationToken::new();
                prepared.push((download.clone(), file.path, file_name, shard_token));
            }
            all_downloads.push(download);
        }
        check(
            !prepared.is_empty(),
            GatewayError::Conflict("destination already exists"),
        )?;

        let torrent_bytes = client.fetch_torrent_bytes(&repo_id).await?;

        {
            let mut store = self.lock()?;
            for (download, _, _, _) in &prepared {
                check(
                    !store
                        .state
                        .downloads
                        .iter()
                        .any(|d| d.name == download.name && d.state.is_incomplete()),
                    GatewayError::Conflict("filename already has an active or paused transfer"),
                )?;
            }
            let previous = store.state.downloads.clone();
            for download in &all_downloads {
                store.state.downloads.push(download.clone());
            }
            let events = all_downloads
                .iter()
                .map(|d| EventKind::DownloadChanged(d.clone()))
                .collect();
            if let Err(error) = store.persist_all(events) {
                store.state.downloads = previous;
                return Err(error.into());
            }
        }

        let first_download = prepared[0].0.clone();
        let torrent_key = group_id.unwrap_or(first_download.id);
        {
            let store = self.lock()?;
            store.record_download_staging(
                torrent_key,
                &store
                    .root
                    .join("openface-torrents")
                    .join(torrent_key.to_string()),
            );
        }
        let joshua_target = JoshuaDownloadTarget {
            instance_id,
            folder: folder.clone(),
            remote_ssh: remote_ssh.clone(),
            tokenizer: None,
        };
        {
            let mut resume_map = self
                .download_resume
                .lock()
                .map_err(poisoned("download resume"))?;
            for (download, _, _, _) in &prepared {
                resume_map.insert(
                    download.id,
                    DownloadResumeSpec::BitTorrent {
                        torrent_key,
                        joshua: joshua_target.clone(),
                    },
                );
            }
        }
        {
            let mut tokens = self.downloads.lock().map_err(poisoned("transfer"))?;
            for (download, _, _, shard_token) in &prepared {
                tokens.insert(download.id, shard_token.clone());
            }
        }

        let gateway = self.clone();
        // Detached BitTorrent monitor task; reports per-file progress and live peer
        // counts via `DownloadChanged`, verifies SHA-256 on completion, and publishes.
        tokio::spawn(async move {
            let mut requested_paths: Vec<String> = prepared
                .iter()
                .map(|(_, path, _, _)| path.clone())
                .collect();
            if let Some((tok_path, _)) = &need_tokenizer {
                requested_paths.push(tok_path.clone());
            }

            let all_tokens_cancelled =
                |items: &[(
                    Download,
                    String,
                    String,
                    tokio_util::sync::CancellationToken,
                )]| { items.iter().all(|(_, _, _, tok)| tok.is_cancelled()) };

            let run_result: Result<()> = async {
                let transfer = gateway
                    .torrents
                    .start_selective(torrent_key, torrent_bytes, &requested_paths)
                    .await?;
                for (download, _, _, shard_token) in &prepared {
                    if shard_token.is_cancelled() {
                        continue;
                    }
                    if let Err(err) = gateway.update_download(download.id, |d| {
                        if d.state == DownloadState::Queued {
                            d.state = DownloadState::Running;
                        }
                    }) {
                        crate::error::handle("mark_torrent_running", &err);
                    }
                }

                let mut last_bytes: Vec<u64> = vec![0; prepared.len()];
                let mut last_peers: Option<u32> = None;
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    let all_cancelled = all_tokens_cancelled(&prepared)
                        || gateway.lock().is_ok_and(|store| {
                            prepared.iter().all(|(dl, _, _, _)| {
                                store
                                    .state
                                    .downloads
                                    .iter()
                                    .find(|d| d.id == dl.id)
                                    .is_none_or(|d| d.state == DownloadState::Cancelled)
                            })
                        });
                    if all_cancelled {
                        return Err(GatewayError::DownloadCancelled);
                    }
                    let progress = crate::torrent::TorrentManager::progress(&transfer.handle);
                    if let Some(err) = progress.error {
                        return Err(
                            crate::torrent::TorrentError::StartFailed { detail: err }.into()
                        );
                    }
                    for (idx, (dl, _, _, shard_token)) in prepared.iter().enumerate() {
                        if shard_token.is_cancelled() {
                            continue;
                        }
                        let matched = &transfer.matched_files[idx];
                        let cur_bytes = progress
                            .file_progress
                            .get(matched.file_index)
                            .copied()
                            .unwrap_or(0);
                        if cur_bytes != last_bytes[idx] || progress.live_peers != last_peers {
                            last_bytes[idx] = cur_bytes;
                            if let Err(err) = gateway.update_download(dl.id, |d| {
                                if d.state.is_incomplete() {
                                    d.received = cur_bytes;
                                    d.peers = progress.live_peers;
                                }
                            }) {
                                crate::error::handle("update_torrent_progress", &err);
                            }
                        }
                    }
                    last_peers = progress.live_peers;
                    if progress.finished {
                        break;
                    }
                }

                // Verify SHA-256 and install tokenizer.json BEFORE marking any GGUF
                // shard complete so Joshua never gets weights without their required tokenizer.
                if let Some((tok_path, expected_tok_sha)) = &need_tokenizer {
                    if all_tokens_cancelled(&prepared) {
                        return Err(GatewayError::DownloadCancelled);
                    }
                    let matched = transfer
                        .matched_files
                        .iter()
                        .find(|m| m.repo_path == *tok_path)
                        .ok_or(GatewayError::Integrity)?;
                    let staged_tok = transfer.output_dir.join(&matched.relative_path);
                    crate::torrent::verify_file_sha256(
                        staged_tok.clone(),
                        expected_tok_sha.clone(),
                    )
                    .await?;
                    if let Some((endpoint, remote_dir)) = &remote_ssh {
                        let any_live_cancel = async {
                            for (_, _, _, tok) in &prepared {
                                tok.cancelled().await;
                            }
                        };
                        tokio::select! {
                            biased;
                            _ = any_live_cancel => return Err(GatewayError::DownloadCancelled),
                            res = crate::joshua::upload_verified_file_to_ssh(
                                endpoint,
                                remote_dir,
                                &folder,
                                crate::joshua::TOKENIZER_FILE,
                                &staged_tok,
                            ) => res?,
                        }
                    } else {
                        let dest_tok = target_dir.join(crate::joshua::TOKENIZER_FILE);
                        if check_local_verified_shard(dest_tok.clone(), expected_tok_sha.clone())
                            .await?
                            .is_none()
                        {
                            publish_file(&staged_tok, &dest_tok, false)?;
                        }
                    }
                }

                // Verify SHA-256 and publish every non-cancelled GGUF shard.
                for (idx, (dl, _, file_name, shard_token)) in prepared.iter().enumerate() {
                    if shard_token.is_cancelled() {
                        continue;
                    }
                    let is_cancelled = gateway.lock().is_ok_and(|store| {
                        store
                            .state
                            .downloads
                            .iter()
                            .find(|d| d.id == dl.id)
                            .is_none_or(|d| d.state == DownloadState::Cancelled)
                    });
                    if is_cancelled {
                        continue;
                    }
                    let matched = &transfer.matched_files[idx];
                    let staged = transfer.output_dir.join(&matched.relative_path);
                    let expected = dl.sha256.clone().ok_or(GatewayError::Integrity)?;
                    let verified =
                        crate::torrent::verify_file_sha256(staged.clone(), expected).await?;
                    let final_len = std::fs::metadata(&staged)
                        .map_err(GatewayError::Partial)?
                        .len();
                    if let Some((endpoint, remote_dir)) = &remote_ssh {
                        tokio::select! {
                            biased;
                            _ = shard_token.cancelled() => continue,
                            res = crate::joshua::upload_verified_file_to_ssh(
                                endpoint, remote_dir, &folder, file_name, &staged,
                            ) => res?,
                        }
                    } else {
                        publish_file(&staged, &target_dir.join(file_name), false)?;
                    }
                    if let Err(err) = gateway.update_download(dl.id, |d| {
                        if d.state != DownloadState::Cancelled {
                            d.received = final_len;
                            d.total = Some(final_len);
                            d.sha256 = Some(verified);
                            d.peers = None;
                            d.state = DownloadState::Complete;
                        }
                    }) {
                        crate::error::handle("complete_torrent_download", &err);
                    }
                }
                Ok(())
            }
            .await;

            if gateway.torrents.remove(torrent_key, true).await
                && let Ok(store) = gateway.lock()
            {
                store.clear_download_staging(torrent_key);
            }
            match run_result {
                Ok(()) => {
                    if let Err(err) = gateway.refresh_joshua_instance(instance_id).await {
                        crate::error::handle("refresh_joshua_after_openface_download", &err);
                    }
                }
                Err(error) => {
                    for (dl, _, _, _) in &prepared {
                        let report = crate::error::report(&error).with_correlation(dl.id);
                        if let Err(err) = gateway.update_download(dl.id, |d| {
                            if d.state != DownloadState::Cancelled
                                && d.state != DownloadState::Complete
                            {
                                d.state = DownloadState::Failed;
                                d.peers = None;
                                crate::error::record("download", &report);
                                d.fail(report);
                            }
                        }) {
                            crate::error::handle("persist_torrent_failure", &err);
                        }
                    }
                }
            }
            if let Ok(mut tokens) = gateway.downloads.lock() {
                for (dl, _, _, _) in &prepared {
                    tokens.remove(&dl.id);
                }
            }
            if let Ok(mut resume) = gateway.download_resume.lock() {
                for (dl, _, _, _) in &prepared {
                    resume.remove(&dl.id);
                }
            }
        });

        if multi {
            Ok(Reply::Ok)
        } else {
            Ok(Reply::Download(first_download))
        }
    }

    /// Spawn a background worker for one resumable HTTP download (direct URL or
    /// Hugging Face model shard), handling Pause, Resume, Cancel, SSH upload,
    /// and Joshua inventory refresh.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_resumable_http_worker(
        &self,
        job: Download,
        url: String,
        target_dir: PathBuf,
        file_name: String,
        overwrite: bool,
        joshua: Option<JoshuaDownloadTarget>,
        limiter: Option<Arc<tokio::sync::Semaphore>>,
    ) -> Result<()> {
        let worker_id = Id::new_v4();
        let token = tokio_util::sync::CancellationToken::new();
        let intent = Arc::new(AtomicU8::new(INTENT_RUNNING));
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        {
            self.downloads
                .lock()
                .map_err(poisoned("transfer"))?
                .insert(job.id, token.clone());
            self.download_workers
                .lock()
                .map_err(poisoned("download workers"))?
                .insert(
                    job.id,
                    ActiveDownloadWorker {
                        worker_id,
                        intent: intent.clone(),
                        done_rx,
                    },
                );
        }
        let gateway = self.clone();
        // Detached background download task; keeps `.part` on disk when paused,
        // removes it on cancel/failure, and publishes atomically once verified.
        tokio::spawn(async move {
            let _done_guard = WorkerDoneGuard(done_tx);
            let cancel_err = |intent: &AtomicU8| match intent.load(Ordering::SeqCst) {
                INTENT_PAUSE => GatewayError::DownloadPaused,
                _ => GatewayError::DownloadCancelled,
            };

            let _permit = match &limiter {
                Some(sem) => match tokio::select! {
                    biased;
                    _ = token.cancelled() => None,
                    p = sem.clone().acquire_owned() => p.ok(),
                } {
                    Some(p) => Some(p),
                    None => {
                        gateway.finish_http_worker_cleanup(
                            worker_id,
                            &job,
                            &target_dir,
                            &file_name,
                            Err(cancel_err(&intent)),
                        );
                        return;
                    }
                },
                None => None,
            };

            let is_remote = joshua
                .as_ref()
                .is_some_and(|target| target.remote_ssh.is_some());
            let result: Result<()> = async {
                if let Some(target) = &joshua
                    && let Some(tokenizer) = &target.tokenizer
                {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => return Err(cancel_err(&intent)),
                        res = fetch_tokenizer(
                            tokenizer,
                            &target_dir,
                            target.remote_ssh.as_ref(),
                            &target.folder,
                        ) => res?,
                    }
                }
                gateway
                    .transfer_resumable_http(
                        &job,
                        &url,
                        &target_dir,
                        &file_name,
                        overwrite,
                        None,
                        &token,
                        Some(&intent),
                        is_remote,
                    )
                    .await?;
                if let Some(target) = &joshua
                    && let Some((endpoint, remote_dir)) = &target.remote_ssh
                {
                    let staged = part_file_path(&target_dir, &file_name, job.id);
                    let verified_sha = gateway.lock().ok().and_then(|store| {
                        store
                            .state
                            .downloads
                            .iter()
                            .find(|d| d.id == job.id)
                            .and_then(|d| d.sha256.clone())
                    });
                    // Reconcile an interrupted SSH upload: if the remote host already
                    // published the exact verified shard before Pause arrived, treat it
                    // as complete instead of failing with a conflict.
                    let already_installed = if let Some(expected_sha) = verified_sha.as_deref() {
                        let remote_sha = tokio::select! {
                            biased;
                            _ = token.cancelled() => {
                                let err = cancel_err(&intent);
                                if !matches!(err, GatewayError::DownloadPaused) {
                                    remove_part_file_safe(&staged, job.id, "cancelled_ssh_reconcile");
                                }
                                return Err(err);
                            }
                            res = crate::joshua::remote_file_sha256(
                                endpoint,
                                remote_dir,
                                &target.folder,
                                &file_name,
                            ) => res?,
                        };
                        match remote_sha {
                            Some(sha) if sha.eq_ignore_ascii_case(expected_sha) => true,
                            Some(_) => {
                                return Err(GatewayError::Conflict("destination already exists"));
                            }
                            None => false,
                        }
                    } else {
                        false
                    };
                    if !already_installed {
                        tokio::select! {
                            biased;
                            _ = token.cancelled() => {
                                let err = cancel_err(&intent);
                                if !matches!(err, GatewayError::DownloadPaused) {
                                    remove_part_file_safe(&staged, job.id, "cancelled_ssh_upload");
                                }
                                return Err(err);
                            }
                            res = crate::joshua::upload_verified_file_to_ssh(
                                endpoint,
                                remote_dir,
                                &target.folder,
                                &file_name,
                                &staged,
                            ) => {
                                res?;
                            }
                        }
                    }
                    remove_part_file_safe(&staged, job.id, "published_ssh_upload");
                    gateway.update_download(job.id, |d| {
                        if d.state != DownloadState::Cancelled {
                            d.state = DownloadState::Complete;
                        }
                    })?;
                }
                Ok(())
            }
            .await;

            let completed_ok = result.is_ok();
            gateway.finish_http_worker_cleanup(worker_id, &job, &target_dir, &file_name, result);

            if completed_ok && let Some(target) = &joshua {
                // For grouped downloads, refresh Joshua once every shard in the group is done.
                let group_done = match job.group_id() {
                    None => true,
                    Some(gid) => gateway.lock().is_ok_and(|store| {
                        store
                            .state
                            .downloads
                            .iter()
                            .filter(|d| d.group_id() == Some(gid))
                            .all(|d| d.state == DownloadState::Complete)
                    }),
                };
                if group_done
                    && let Err(err) = gateway.refresh_joshua_instance(target.instance_id).await
                {
                    crate::error::handle("refresh_joshua_after_download", &err);
                }
            }
        });
        Ok(())
    }

    fn finish_http_worker_cleanup(
        &self,
        worker_id: Id,
        job: &Download,
        target_dir: &Path,
        file_name: &str,
        result: Result<()>,
    ) {
        // Only the currently registered worker may clean up shared resources for `job.id`.
        let is_owner = self.download_workers.lock().ok().is_some_and(|workers| {
            workers
                .get(&job.id)
                .is_some_and(|w| w.worker_id == worker_id)
        });
        if !is_owner {
            return;
        }

        match result {
            Ok(()) => {
                if let Ok(mut resume) = self.download_resume.lock() {
                    resume.remove(&job.id);
                }
                if let Ok(store) = self.lock() {
                    store.clear_download_staging(job.id);
                }
            }
            Err(GatewayError::DownloadPaused) => {
                // Keep `.part`, `download_resume`, and `download_staging` intact so
                // ResumeDownload can continue or startup recovery can clean up.
            }
            Err(GatewayError::DownloadCancelled) => {
                let part = part_file_path(target_dir, file_name, job.id);
                let removed = remove_part_file_safe(&part, job.id, "worker_cancelled");
                if let Ok(mut resume) = self.download_resume.lock() {
                    resume.remove(&job.id);
                }
                if removed && let Ok(store) = self.lock() {
                    store.clear_download_staging(job.id);
                }
            }
            Err(error) => {
                let part = part_file_path(target_dir, file_name, job.id);
                let removed = remove_part_file_safe(&part, job.id, "worker_failed");
                if let Ok(mut resume) = self.download_resume.lock() {
                    resume.remove(&job.id);
                }
                if removed && let Ok(store) = self.lock() {
                    store.clear_download_staging(job.id);
                }
                let report = crate::error::report(&error).with_correlation(job.id);
                let update = self.update_download(job.id, |d| {
                    if d.state != DownloadState::Cancelled && d.state != DownloadState::Paused {
                        d.state = DownloadState::Failed;
                        crate::error::record("download", &report);
                        d.fail(report);
                    }
                });
                if let Err(err) = update {
                    crate::error::handle("persist_download_failure", &err);
                }
            }
        }
        if let Ok(mut workers) = self.download_workers.lock()
            && workers
                .get(&job.id)
                .is_some_and(|w| w.worker_id == worker_id)
        {
            workers.remove(&job.id);
            if let Ok(mut tokens) = self.downloads.lock() {
                tokens.remove(&job.id);
            }
        }
    }

    /// Stream an HTTP download into a deterministic `.part` file with Range
    /// resume, Pause preservation, Cancel cleanup, and full SHA-256 verification.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn transfer_resumable_http(
        &self,
        download: &Download,
        url: &str,
        target: &Path,
        file_name: &str,
        overwrite: bool,
        recheck: Option<PublishRecheck<'_>>,
        token: &tokio_util::sync::CancellationToken,
        intent: Option<&AtomicU8>,
        defer_complete: bool,
    ) -> Result<()> {
        let part_path = part_file_path(target, file_name, download.id);
        let raw_existing_len = existing_part_len_nofollow(&part_path)?;
        let validator =
            self.download_resume
                .lock()
                .ok()
                .and_then(|map| match map.get(&download.id) {
                    Some(DownloadResumeSpec::Http { validator, .. }) => validator.clone(),
                    _ => None,
                });

        // Never resume via HTTP Range unless either a strong representation
        // validator (`If-Range`) or a caller-supplied SHA-256 protects against
        // splicing two different versions of a mutable URL.
        let can_resume_range =
            raw_existing_len > 0 && (validator.is_some() || download.sha256.is_some());
        let existing_len = if can_resume_range {
            raw_existing_len
        } else {
            0
        };

        let response = tokio::select! {
            biased;
            _ = token.cancelled() => {
                return Err(self.pause_or_cancel_error(download.id, intent));
            }
            res = crate::network::public_get_range(
                url,
                (existing_len > 0).then_some(existing_len),
                validator.as_deref(),
            ) => res?,
        };

        self.transfer_resumable_response(
            download,
            url,
            target,
            file_name,
            overwrite,
            recheck,
            token,
            intent,
            defer_complete,
            existing_len,
            response,
        )
        .await
    }

    /// Execute the resumable transfer loop given an already-fetched HTTP response
    /// (also directly testable against local mock servers).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn transfer_resumable_response(
        &self,
        download: &Download,
        url: &str,
        target: &Path,
        file_name: &str,
        overwrite: bool,
        recheck: Option<PublishRecheck<'_>>,
        token: &tokio_util::sync::CancellationToken,
        intent: Option<&AtomicU8>,
        defer_complete: bool,
        existing_len: u64,
        mut response: reqwest::Response,
    ) -> Result<()> {
        let part_path = part_file_path(target, file_name, download.id);

        if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            // Check if the partial file already holds the entire resource.
            let already_complete = existing_len > 0
                && response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range)
                    .is_some_and(|(_, total)| total == Some(existing_len));
            if already_complete {
                let hasher = hash_existing_prefix(part_path.clone(), existing_len).await?;
                return self.finalize_part_file(
                    download,
                    target,
                    file_name,
                    &part_path,
                    overwrite,
                    recheck,
                    defer_complete,
                    hasher,
                    existing_len,
                    Some(existing_len),
                );
            }
            // Otherwise restart from byte 0.
            remove_part_file_safe(&part_path, download.id, "restart_after_416");
            response = tokio::select! {
                biased;
                _ = token.cancelled() => return Err(self.pause_or_cancel_error(download.id, intent)),
                res = crate::network::public_get(url) => res?,
            };
        }

        let is_partial =
            response.status() == reqwest::StatusCode::PARTIAL_CONTENT && existing_len > 0;
        let new_validator = response_validator(response.headers());
        if let Ok(mut map) = self.download_resume.lock()
            && let Some(DownloadResumeSpec::Http { validator, .. }) = map.get_mut(&download.id)
        {
            if is_partial {
                if new_validator.is_some() {
                    *validator = new_validator;
                }
            } else {
                // Full response replaces any prior partial data: clear stale validator if none sent.
                *validator = new_validator;
            }
        }

        let (mut received, total, mut hasher, mut file) = if is_partial {
            let parsed_range = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range);
            let Some((Some(start), range_total)) = parsed_range else {
                return Err(GatewayError::Invalid(
                    "server returned 206 Partial Content without a valid Content-Range",
                ));
            };
            check(
                start == existing_len,
                GatewayError::Length {
                    expected: existing_len,
                    received: start,
                },
            )?;
            let hasher = hash_existing_prefix(part_path.clone(), existing_len).await?;
            let mut file = open_part_file_nofollow(&part_path, false, false)
                .await
                .map_err(GatewayError::Partial)?;
            file.seek(std::io::SeekFrom::End(0))
                .await
                .map_err(GatewayError::Partial)?;
            let total =
                range_total.or_else(|| response.content_length().map(|rem| existing_len + rem));
            (existing_len, total, hasher, file)
        } else {
            let file = open_part_file_nofollow(&part_path, true, true)
                .await
                .map_err(GatewayError::Partial)?;
            (0u64, response.content_length(), Sha256::new(), file)
        };

        let updated = self.update_download(download.id, |d| {
            if d.state != DownloadState::Cancelled && d.state != DownloadState::Paused {
                d.state = DownloadState::Running;
                d.received = received;
                if total.is_some() {
                    d.total = total;
                }
            }
        })?;
        if updated.state == DownloadState::Paused {
            if let Err(err) = file.sync_all().await {
                tracing::debug!(id = %download.id, %err, "could not flush partial file on pause");
            }
            return Err(GatewayError::DownloadPaused);
        }
        check(
            updated.state != DownloadState::Cancelled,
            GatewayError::DownloadCancelled,
        )?;

        let mut stream = response.bytes_stream();
        let mut last_event = std::time::Instant::now();
        loop {
            let next = tokio::select! {
                biased;
                _ = token.cancelled() => {
                    file.sync_all().await.map_err(GatewayError::Partial)?;
                    let err = self.pause_or_cancel_error(download.id, intent);
                    if matches!(err, GatewayError::DownloadPaused)
                        && let Err(update_err) = self.update_download(download.id, |d| {
                            d.received = received;
                        })
                    {
                        crate::error::handle("persist_paused_progress", &update_err);
                    }
                    return Err(err);
                }
                chunk = stream.next() => chunk,
            };
            let Some(bytes) = next else {
                break;
            };
            let bytes = bytes.map_err(crate::network::transport)?;
            if let Some(i) = intent {
                match i.load(Ordering::SeqCst) {
                    INTENT_PAUSE => {
                        file.sync_all().await.map_err(GatewayError::Partial)?;
                        if let Err(update_err) = self.update_download(download.id, |d| {
                            d.received = received;
                        }) {
                            crate::error::handle("persist_paused_progress", &update_err);
                        }
                        return Err(GatewayError::DownloadPaused);
                    }
                    INTENT_CANCEL => return Err(GatewayError::DownloadCancelled),
                    _ => {}
                }
            }
            file.write_all(&bytes)
                .await
                .map_err(GatewayError::Partial)?;
            hasher.update(&bytes);
            received += bytes.len() as u64;
            if last_event.elapsed() >= std::time::Duration::from_millis(250) {
                self.update_download(download.id, |d| d.received = received)?;
                last_event = std::time::Instant::now();
            }
        }
        file.sync_all().await.map_err(GatewayError::Partial)?;
        drop(file);

        self.finalize_part_file(
            download,
            target,
            file_name,
            &part_path,
            overwrite,
            recheck,
            defer_complete,
            hasher,
            received,
            total,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_part_file(
        &self,
        download: &Download,
        target: &Path,
        file_name: &str,
        part_path: &Path,
        overwrite: bool,
        recheck: Option<PublishRecheck<'_>>,
        defer_complete: bool,
        hasher: Sha256,
        received: u64,
        total: Option<u64>,
    ) -> Result<()> {
        let digest = format!("{:x}", hasher.finalize());
        check(
            download
                .sha256
                .as_ref()
                .is_none_or(|expected| expected.eq_ignore_ascii_case(&digest)),
            GatewayError::Integrity,
        )?;
        if let Some(expected) = total {
            check(
                expected == received,
                GatewayError::Length { expected, received },
            )?;
        }
        let mut store = self.lock()?;
        if let Some(recheck) = recheck {
            recheck(&store)?;
        }
        let current = store
            .state
            .downloads
            .iter_mut()
            .find(|d| d.id == download.id)
            .ok_or(GatewayError::NotFound("download disappeared"))?;
        check(
            current.state != DownloadState::Cancelled,
            GatewayError::DownloadCancelled,
        )?;
        if !defer_complete {
            let destination = target.join(file_name);
            publish_file(part_path, &destination, overwrite)?;
            current.state = DownloadState::Complete;
        }
        current.received = received;
        if current.total.is_none() {
            current.total = Some(received);
        }
        current.sha256 = Some(digest);
        let event = current.clone();
        store.persist(Some(EventKind::DownloadChanged(event)))?;
        Ok(())
    }

    fn pause_or_cancel_error(&self, id: Id, intent: Option<&AtomicU8>) -> GatewayError {
        if let Some(intent) = intent {
            return match intent.load(Ordering::SeqCst) {
                INTENT_PAUSE => GatewayError::DownloadPaused,
                _ => GatewayError::DownloadCancelled,
            };
        }
        let is_paused = self.lock().ok().is_some_and(|store| {
            store
                .state
                .downloads
                .iter()
                .any(|d| d.id == id && d.state == DownloadState::Paused)
        });
        if is_paused {
            GatewayError::DownloadPaused
        } else {
            GatewayError::DownloadCancelled
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::HeaderMap, http::StatusCode, routing::get};

    #[test]
    fn parse_content_range_handles_partial_and_unsatisfiable_headers() {
        assert_eq!(
            parse_content_range("bytes 500-999/1000"),
            Some((Some(500), Some(1000)))
        );
        assert_eq!(parse_content_range("bytes 0-9/*"), Some((Some(0), None)));
        assert_eq!(
            parse_content_range("bytes */1024"),
            Some((None, Some(1024)))
        );
        assert_eq!(parse_content_range("bytes 20-10/100"), None);
        assert_eq!(parse_content_range("items 0-5/10"), None);
    }

    #[tokio::test]
    async fn resumable_http_transfer_resumes_from_partial_file_and_verifies_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let payload = b"0123456789abcdef-second-half-of-model-shard".to_vec();
        let full_sha = format!("{:x}", Sha256::digest(&payload));
        let split_at = 16usize;

        let served = payload.clone();
        let app = Router::new().route(
            "/shard.gguf",
            get(move |headers: HeaderMap| {
                let data = served.clone();
                async move {
                    if let Some(range) = headers
                        .get(axum::http::header::RANGE)
                        .and_then(|v| v.to_str().ok())
                        && let Some(start) = range
                            .strip_prefix("bytes=")
                            .and_then(|r| r.strip_suffix('-'))
                            .and_then(|n| n.parse::<usize>().ok())
                        && start < data.len()
                    {
                        let slice = data[start..].to_vec();
                        let end = data.len() - 1;
                        return (
                            StatusCode::PARTIAL_CONTENT,
                            [(
                                axum::http::header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{}", data.len()),
                            )],
                            slice,
                        );
                    }
                    (
                        StatusCode::OK,
                        [(axum::http::header::CONTENT_RANGE, String::new())],
                        data,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });

        let target_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&target_dir).unwrap();
        let download = Download {
            id: Id::new_v4(),
            name: "shard.gguf".into(),
            source: format!("http://{addr}"),
            received: split_at as u64,
            total: Some(payload.len() as u64),
            state: DownloadState::Queued,
            error: None,
            sha256: Some(full_sha.clone()),
            failure: None,
            joshua_instance: None,
            group: None,
            resumable: true,
            transport: DownloadTransport::Http,
            peers: None,
        };
        {
            let mut store = gateway.lock().unwrap();
            store.state.downloads.push(download.clone());
            store.persist(None).unwrap();
        }
        // Pre-populate the `.part` file with the first half, as if paused earlier.
        let part = part_file_path(&target_dir, &download.name, download.id);
        std::fs::write(&part, &payload[..split_at]).unwrap();

        let url = format!("http://{addr}/shard.gguf");
        let response = reqwest::Client::new()
            .get(&url)
            .header(reqwest::header::RANGE, format!("bytes={split_at}-"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);

        let token = tokio_util::sync::CancellationToken::new();
        gateway
            .transfer_resumable_response(
                &download,
                &url,
                &target_dir,
                &download.name,
                false,
                None,
                &token,
                None,
                false,
                split_at as u64,
                response,
            )
            .await
            .unwrap();

        let final_path = target_dir.join("shard.gguf");
        assert_eq!(std::fs::read(&final_path).unwrap(), payload);
        assert!(!part.exists(), "part file should be published");
        let saved = gateway
            .lock()
            .unwrap()
            .state
            .downloads
            .iter()
            .find(|d| d.id == download.id)
            .cloned()
            .unwrap();
        assert_eq!(saved.state, DownloadState::Complete);
        assert_eq!(saved.received, payload.len() as u64);
        assert_eq!(saved.sha256.as_deref(), Some(full_sha.as_str()));

        server.abort();
    }

    #[tokio::test]
    async fn pause_keeps_part_file_and_cancel_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let target_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&target_dir).unwrap();

        let id = Id::new_v4();
        let file_name = format!("{}.gguf", Id::new_v4().simple());
        let part = part_file_path(&target_dir, &file_name, id);
        std::fs::write(&part, b"partial-bytes").unwrap();

        let download = Download {
            id,
            name: file_name.clone(),
            source: "https://models.example.org".into(),
            received: 13,
            total: Some(100),
            state: DownloadState::Running,
            error: None,
            sha256: None,
            failure: None,
            joshua_instance: None,
            group: None,
            resumable: true,
            transport: DownloadTransport::Http,
            peers: None,
        };
        {
            let mut store = gateway.lock().unwrap();
            store.state.downloads.push(download);
            store.persist(None).unwrap();
        }
        let token = tokio_util::sync::CancellationToken::new();
        gateway.downloads.lock().unwrap().insert(id, token.clone());
        gateway.download_resume.lock().unwrap().insert(
            id,
            DownloadResumeSpec::Http {
                url: format!("https://models.example.org/{file_name}"),
                target_dir: target_dir.clone(),
                file_name,
                overwrite: false,
                validator: None,
                joshua: None,
            },
        );

        let reply = gateway
            .handle(a206_core::Command::PauseDownload { id })
            .await
            .unwrap();
        assert!(
            matches!(&reply, Reply::Download(d) if d.id == id && d.state == DownloadState::Paused),
            "{reply:?}"
        );
        assert!(token.is_cancelled(), "pause must cancel active transfer");
        assert!(part.exists(), "pause must preserve .part file for resume");
        assert!(
            gateway.download_resume.lock().unwrap().contains_key(&id),
            "pause must keep resume metadata"
        );
        let state = gateway
            .lock()
            .unwrap()
            .state
            .downloads
            .iter()
            .find(|d| d.id == id)
            .unwrap()
            .state
            .clone();
        assert_eq!(state, DownloadState::Paused);

        let reply = gateway
            .handle(a206_core::Command::CancelDownload { id })
            .await
            .unwrap();
        assert!(
            matches!(&reply, Reply::Download(d) if d.id == id && d.state == DownloadState::Cancelled)
                || matches!(&reply, Reply::Ok),
            "{reply:?}"
        );
        assert!(!part.exists(), "cancel must delete .part file");
        assert!(
            !gateway.download_resume.lock().unwrap().contains_key(&id),
            "cancel must drop resume metadata"
        );
        let state = gateway
            .lock()
            .unwrap()
            .state
            .downloads
            .iter()
            .find(|d| d.id == id)
            .unwrap()
            .state
            .clone();
        assert_eq!(state, DownloadState::Cancelled);
    }

    #[tokio::test]
    async fn group_pause_and_cancel_only_affect_incomplete_shards() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let target_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&target_dir).unwrap();

        let group_id = Id::new_v4();
        let stem = Id::new_v4().simple().to_string();
        let label = format!("{stem}-Q4_K_M.gguf");
        let id1 = Id::new_v4();
        let id2 = Id::new_v4();
        let shard2_name = format!("{stem}-Q4_K_M-00002-of-00002.gguf");
        let part2 = part_file_path(&target_dir, &shard2_name, id2);
        std::fs::write(&part2, b"shard-2-partial").unwrap();

        let d1 = Download {
            id: id1,
            name: format!("{stem}-Q4_K_M-00001-of-00002.gguf"),
            source: "https://models.example.org".into(),
            received: 100,
            total: Some(100),
            state: DownloadState::Complete,
            error: None,
            sha256: None,
            failure: None,
            joshua_instance: None,
            group: Some(Box::new(DownloadGroup {
                id: group_id,
                label: label.clone(),
                part_index: 1,
                part_total: 2,
            })),
            resumable: true,
            transport: DownloadTransport::Http,
            peers: None,
        };
        let d2 = Download {
            id: id2,
            name: shard2_name.clone(),
            source: "https://models.example.org".into(),
            received: 15,
            total: Some(100),
            state: DownloadState::Running,
            error: None,
            sha256: None,
            failure: None,
            joshua_instance: None,
            group: Some(Box::new(DownloadGroup {
                id: group_id,
                label,
                part_index: 2,
                part_total: 2,
            })),
            resumable: true,
            transport: DownloadTransport::Http,
            peers: None,
        };
        {
            let mut store = gateway.lock().unwrap();
            store.state.downloads.push(d1);
            store.state.downloads.push(d2);
            store.persist(None).unwrap();
        }
        gateway.download_resume.lock().unwrap().insert(
            id2,
            DownloadResumeSpec::Http {
                url: format!("https://models.example.org/{shard2_name}"),
                target_dir: target_dir.clone(),
                file_name: shard2_name,
                overwrite: false,
                validator: None,
                joshua: None,
            },
        );

        let reply = gateway
            .handle(a206_core::Command::PauseDownloadGroup { group_id })
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
        assert!(part2.exists());
        {
            let store = gateway.lock().unwrap();
            assert_eq!(
                store
                    .state
                    .downloads
                    .iter()
                    .find(|d| d.id == id1)
                    .unwrap()
                    .state,
                DownloadState::Complete
            );
            assert_eq!(
                store
                    .state
                    .downloads
                    .iter()
                    .find(|d| d.id == id2)
                    .unwrap()
                    .state,
                DownloadState::Paused
            );
        }

        let reply = gateway
            .handle(a206_core::Command::CancelDownloadGroup { group_id })
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
        assert!(!part2.exists());
        {
            let store = gateway.lock().unwrap();
            assert_eq!(
                store
                    .state
                    .downloads
                    .iter()
                    .find(|d| d.id == id1)
                    .unwrap()
                    .state,
                DownloadState::Complete
            );
            assert_eq!(
                store
                    .state
                    .downloads
                    .iter()
                    .find(|d| d.id == id2)
                    .unwrap()
                    .state,
                DownloadState::Cancelled
            );
        }
    }

    #[tokio::test]
    async fn sealed_gateway_rejects_model_source_downloads_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let key = crate::store::StoreKey::new("07".repeat(32)).unwrap();
        let gateway = Gateway::open_sealed(dir.path(), &key).unwrap();

        let cmds = [
            a206_core::Command::DownloadModelFiles {
                source: ModelSource::OpenFace,
                instance_id: Id::new_v4(),
                repo_id: format!("org/{}", Id::new_v4().simple()),
                file_paths: vec![format!("{}.gguf", Id::new_v4().simple())],
                group_label: None,
                mirror: None,
            },
            a206_core::Command::ResumeDownload { id: Id::new_v4() },
            a206_core::Command::ResumeDownloadGroup {
                group_id: Id::new_v4(),
            },
        ];
        for cmd in cmds {
            let err = gateway.handle(cmd).await.unwrap_err();
            assert!(
                matches!(err, GatewayError::Sealed("Downloading")),
                "expected GatewayError::Sealed(\"Downloading\"), got {err:?}"
            );
        }
    }

    #[test]
    fn publish_file_no_overwrite_never_clobbers_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("staged.part");
        let dst = dir.path().join("existing.gguf");
        std::fs::write(&src, b"new-content").unwrap();
        std::fs::write(&dst, b"original-content").unwrap();

        let err = publish_file(&src, &dst, false).unwrap_err();
        assert!(matches!(err, GatewayError::Conflict(_)), "{err:?}");
        assert_eq!(std::fs::read(&dst).unwrap(), b"original-content");
        assert!(src.exists(), "source must remain untouched on conflict");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staging_symlink_is_rejected_without_following() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"do-not-touch").unwrap();
        let link = dir.path().join("evil.gguf.part");
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        assert!(existing_part_len_nofollow(&link).is_err());
        assert!(open_part_file_nofollow(&link, true, true).await.is_err());
        assert!(open_part_file_nofollow(&link, false, false).await.is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-touch");
    }

    #[tokio::test]
    async fn check_local_verified_shard_reuses_matching_and_rejects_mismatched() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"verified-shard-bytes";
        let expected = format!("{:x}", Sha256::digest(data));
        let path = dir.path().join("model-00001-of-00002.gguf");

        assert_eq!(
            check_local_verified_shard(path.clone(), expected.clone())
                .await
                .unwrap(),
            None
        );

        std::fs::write(&path, data).unwrap();
        assert_eq!(
            check_local_verified_shard(path.clone(), expected.clone())
                .await
                .unwrap(),
            Some(data.len() as u64)
        );

        let wrong = "0".repeat(64);
        let err = check_local_verified_shard(path, wrong).await.unwrap_err();
        assert!(matches!(err, GatewayError::Conflict(_)), "{err:?}");
    }

    #[test]
    fn stale_worker_cleanup_cannot_remove_replacement_worker_resources() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let target_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&target_dir).unwrap();

        let id = Id::new_v4();
        let file_name = format!("{}.gguf", Id::new_v4().simple());
        let part = part_file_path(&target_dir, &file_name, id);
        std::fs::write(&part, b"replacement-partial").unwrap();

        let download = Download {
            id,
            name: file_name.clone(),
            source: "https://models.example.org".into(),
            received: 19,
            total: Some(100),
            state: DownloadState::Running,
            error: None,
            sha256: None,
            failure: None,
            joshua_instance: None,
            group: None,
            resumable: true,
            transport: DownloadTransport::Http,
            peers: None,
        };
        let old_worker_id = Id::new_v4();
        let new_worker_id = Id::new_v4();
        let new_token = tokio_util::sync::CancellationToken::new();
        let (_tx, done_rx) = tokio::sync::watch::channel(false);
        gateway
            .downloads
            .lock()
            .unwrap()
            .insert(id, new_token.clone());
        gateway.download_workers.lock().unwrap().insert(
            id,
            ActiveDownloadWorker {
                worker_id: new_worker_id,
                intent: Arc::new(AtomicU8::new(INTENT_RUNNING)),
                done_rx,
            },
        );
        gateway.download_resume.lock().unwrap().insert(
            id,
            DownloadResumeSpec::Http {
                url: format!("https://models.example.org/{file_name}"),
                target_dir: target_dir.clone(),
                file_name: file_name.clone(),
                overwrite: false,
                validator: None,
                joshua: None,
            },
        );

        // Stale worker tries to clean up after being superseded by `new_worker_id`.
        gateway.finish_http_worker_cleanup(
            old_worker_id,
            &download,
            &target_dir,
            &file_name,
            Err(GatewayError::DownloadCancelled),
        );

        assert!(
            part.exists(),
            "stale worker must not delete replacement .part"
        );
        assert!(
            gateway.downloads.lock().unwrap().contains_key(&id),
            "stale worker must not remove replacement cancellation token"
        );
        assert!(
            gateway.download_resume.lock().unwrap().contains_key(&id),
            "stale worker must not remove replacement resume spec"
        );
    }

    #[test]
    fn store_restart_reclaims_abandoned_part_files_and_tracked_torrent_staging_only() {
        let dir = tempfile::tempdir().unwrap();
        let downloads_dir = dir.path().join("downloads");
        std::fs::create_dir_all(&downloads_dir).unwrap();
        let id = Id::new_v4();
        let torrent_key = Id::new_v4();
        let part = part_file_path(&downloads_dir, "paused.gguf", id);
        std::fs::write(&part, b"abandoned-bytes").unwrap();
        let torrent_dir = dir
            .path()
            .join("openface-torrents")
            .join(torrent_key.to_string());
        std::fs::create_dir_all(&torrent_dir).unwrap();
        std::fs::write(torrent_dir.join("shard.gguf"), b"torrent-bytes").unwrap();

        // An unrelated directory placed beside tracked torrent staging must never be deleted.
        let unrelated_dir = dir.path().join("openface-torrents").join("models");
        std::fs::create_dir_all(&unrelated_dir).unwrap();
        let unrelated_file = unrelated_dir.join("installed.gguf");
        std::fs::write(&unrelated_file, b"keep-me").unwrap();

        {
            let gateway = Gateway::open(dir.path()).unwrap();
            let mut store = gateway.lock().unwrap();
            store.state.downloads.push(Download {
                id,
                name: "paused.gguf".into(),
                source: "https://models.example.org".into(),
                received: 15,
                total: Some(100),
                state: DownloadState::Paused,
                error: None,
                sha256: None,
                failure: None,
                joshua_instance: None,
                group: None,
                resumable: true,
                transport: DownloadTransport::Http,
                peers: None,
            });
            store.persist(None).unwrap();
            store.record_download_staging(id, &part);
            store.record_download_staging(torrent_key, &torrent_dir);
        }

        // Reopen gateway (simulating process restart).
        let restarted = Gateway::open(dir.path()).unwrap();
        assert!(!part.exists(), "restart must reclaim abandoned .part file");
        assert!(
            !torrent_dir.exists(),
            "restart must reclaim tracked abandoned torrent staging dir"
        );
        assert_eq!(
            std::fs::read(&unrelated_file).unwrap(),
            b"keep-me",
            "restart must never delete untracked directories"
        );
        let saved = restarted
            .lock()
            .unwrap()
            .state
            .downloads
            .iter()
            .find(|d| d.id == id)
            .cloned()
            .unwrap();
        assert_eq!(saved.state, DownloadState::Failed);
        assert!(!saved.resumable);
    }
}
