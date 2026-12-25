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
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

const MAX_MODEL_DOWNLOAD_FILES: usize = 64;
const MAX_CONCURRENT_HTTP_SHARDS: usize = 2;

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

/// Move `src` to `dst`, falling back to copy + rename when moving across filesystems.
fn publish_file(src: &Path, dst: &Path, overwrite: bool) -> Result<()> {
    if !overwrite && dst.exists() {
        return Err(GatewayError::Conflict("destination already exists"));
    }
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            let tmp_name = format!(
                ".{}.publish.tmp",
                dst.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("download")
            );
            let tmp_dst = dst
                .parent()
                .map_or_else(|| PathBuf::from(&tmp_name), |p| p.join(&tmp_name));
            if let Err(copy_err) = std::fs::copy(src, &tmp_dst) {
                std::fs::remove_file(&tmp_dst).ok();
                tracing::debug!(%rename_err, %copy_err, "cross-device publish copy failed");
                return Err(GatewayError::Publish(copy_err));
            }
            if let Err(err) = std::fs::rename(&tmp_dst, dst) {
                std::fs::remove_file(&tmp_dst).ok();
                return Err(GatewayError::Publish(err));
            }
            if let Err(err) = std::fs::remove_file(src) {
                tracing::debug!(%err, "could not remove staged source after cross-device copy");
            }
            Ok(())
        }
    }
}

/// Compute SHA-256 of the first `len` bytes of an existing `.part` file.
async fn hash_existing_prefix(path: PathBuf, len: u64) -> Result<Sha256> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = std::fs::File::open(&path).map_err(GatewayError::Partial)?;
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
            {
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
                store.persist(Some(EventKind::DownloadChanged(event)))?;
            }
            self.torrents.pause(torrent_key).await?;
            return Ok(Reply::Ok);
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
        if let Some(token) = self
            .downloads
            .lock()
            .map_err(poisoned("transfer"))?
            .get(&id)
        {
            token.cancel();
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
        if let Some(token) = self
            .downloads
            .lock()
            .map_err(poisoned("transfer"))?
            .get(&id)
        {
            token.cancel();
        }
        match spec {
            Some(DownloadResumeSpec::Http {
                target_dir,
                file_name,
                ..
            }) => {
                let part = part_file_path(&target_dir, &file_name, id);
                if part.exists()
                    && let Err(err) = std::fs::remove_file(&part)
                {
                    tracing::debug!(%id, %err, "could not remove partial file on cancel");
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
                if !others_incomplete {
                    self.torrents.remove(torrent_key, true).await;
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
            let tokens = self.downloads.lock().map_err(poisoned("transfer"))?;
            for id in ids {
                if let Some(token) = tokens.get(&id) {
                    token.cancel();
                }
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
        {
            let tokens = self.downloads.lock().map_err(poisoned("transfer"))?;
            for id in &cancelled_ids {
                if let Some(token) = tokens.get(id) {
                    token.cancel();
                }
            }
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
                    if part.exists()
                        && let Err(err) = std::fs::remove_file(&part)
                    {
                        tracing::debug!(%id, %err, "could not remove partial file on group cancel");
                    }
                }
                DownloadResumeSpec::BitTorrent { torrent_key, .. } => {
                    removed_torrent = Some(torrent_key);
                }
            }
        }
        if let Some(key) = removed_torrent {
            self.torrents.remove(key, true).await;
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

        let mut prepared = Vec::with_capacity(selected.len());
        for (idx, (file, origin)) in selected.into_iter().enumerate() {
            let file_name = Path::new(&file.path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .ok_or_else(|| crate::hub::HubError::InvalidFilePath {
                    path: file.path.clone(),
                })?;
            let download = Download {
                id: Id::new_v4(),
                name: file_name.clone(),
                source: origin,
                received: 0,
                total: (file.size_bytes > 0).then_some(file.size_bytes),
                state: DownloadState::Queued,
                error: None,
                sha256: file.sha256,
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
            prepared.push((download, file.download_url, file_name));
        }

        let (target_dir, remote_ssh) = {
            let mut store = self.lock()?;
            let (dir, remote) = match &instance_config.host {
                JoshuaHost::Local => (
                    model_folder(
                        &crate::joshua::resolve_local_models_dir(&instance_config.models_dir)?,
                        &folder,
                    )?,
                    None,
                ),
                JoshuaHost::Ssh { endpoint, .. } => {
                    let staging = store.root.join("joshua-staging");
                    std::fs::create_dir_all(&staging).map_err(GatewayError::DownloadDirectory)?;
                    (
                        staging,
                        Some((endpoint.clone(), instance_config.models_dir.clone())),
                    )
                }
            };
            for (download, _, _) in &prepared {
                if remote.is_none() {
                    check(
                        !dir.join(&download.name).exists(),
                        GatewayError::Conflict("destination already exists"),
                    )?;
                }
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
            for (download, _, _) in &prepared {
                store.state.downloads.push(download.clone());
            }
            let events = prepared
                .iter()
                .map(|(d, _, _)| EventKind::DownloadChanged(d.clone()))
                .collect();
            if let Err(error) = store.persist_all(events) {
                store.state.downloads = previous;
                return Err(error.into());
            }
            (dir, remote)
        };

        let limiter =
            multi.then(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HTTP_SHARDS)));
        let first_download = prepared[0].0.clone();
        for (idx, (download, url, file_name)) in prepared.into_iter().enumerate() {
            let joshua = JoshuaDownloadTarget {
                instance_id,
                folder: folder.clone(),
                remote_ssh: remote_ssh.clone(),
                // Fetch tokenizer once on the first shard.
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

        let torrent_bytes = client.fetch_torrent_bytes(&repo_id).await?;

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

        let mut prepared = Vec::with_capacity(selected.len());
        for (idx, file) in selected.into_iter().enumerate() {
            let file_name = Path::new(&file.path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .ok_or_else(|| crate::hub::HubError::InvalidFilePath {
                    path: file.path.clone(),
                })?;
            let download = Download {
                id: Id::new_v4(),
                name: file_name.clone(),
                source: client.origin_str(),
                received: 0,
                total: (file.size_bytes > 0).then_some(file.size_bytes),
                state: DownloadState::Queued,
                error: None,
                sha256: file.sha256.clone(),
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
                peers: Some(0),
            };
            prepared.push((download, file.path, file_name));
        }

        let (target_dir, remote_ssh) = {
            let mut store = self.lock()?;
            let (dir, remote) = match &instance_config.host {
                JoshuaHost::Local => (
                    model_folder(
                        &crate::joshua::resolve_local_models_dir(&instance_config.models_dir)?,
                        &folder,
                    )?,
                    None,
                ),
                JoshuaHost::Ssh { endpoint, .. } => {
                    let staging = store.root.join("joshua-staging");
                    std::fs::create_dir_all(&staging).map_err(GatewayError::DownloadDirectory)?;
                    (
                        staging,
                        Some((endpoint.clone(), instance_config.models_dir.clone())),
                    )
                }
            };
            for (download, _, _) in &prepared {
                if remote.is_none() {
                    check(
                        !dir.join(&download.name).exists(),
                        GatewayError::Conflict("destination already exists"),
                    )?;
                }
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
            for (download, _, _) in &prepared {
                store.state.downloads.push(download.clone());
            }
            let events = prepared
                .iter()
                .map(|(d, _, _)| EventKind::DownloadChanged(d.clone()))
                .collect();
            if let Err(error) = store.persist_all(events) {
                store.state.downloads = previous;
                return Err(error.into());
            }
            (dir, remote)
        };

        let first_download = prepared[0].0.clone();
        let torrent_key = group_id.unwrap_or(first_download.id);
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
            for (download, _, _) in &prepared {
                resume_map.insert(
                    download.id,
                    DownloadResumeSpec::BitTorrent {
                        torrent_key,
                        joshua: joshua_target.clone(),
                    },
                );
            }
        }

        let token = tokio_util::sync::CancellationToken::new();
        {
            let mut tokens = self.downloads.lock().map_err(poisoned("transfer"))?;
            for (download, _, _) in &prepared {
                tokens.insert(download.id, token.clone());
            }
        }

        let gateway = self.clone();
        let tokenizer_file = repo.tokenizer_file;
        // Detached BitTorrent monitor task; reports per-file progress and live peer
        // counts via `DownloadChanged`, verifies SHA-256 on completion, and publishes.
        tokio::spawn(async move {
            let mut requested_paths: Vec<String> =
                prepared.iter().map(|(_, path, _)| path.clone()).collect();
            let tokenizer_repo_path = tokenizer_file.as_ref().map(|t| t.path.clone());
            if let Some(tok_path) = &tokenizer_repo_path {
                requested_paths.push(tok_path.clone());
            }

            let run_result: Result<()> = async {
                let transfer = gateway
                    .torrents
                    .start_selective(torrent_key, torrent_bytes, &requested_paths)
                    .await?;
                for (download, _, _) in &prepared {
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
                    tokio::select! {
                        _ = token.cancelled() => {
                            return Err(GatewayError::DownloadCancelled);
                        }
                        _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {}
                    }
                    let all_cancelled = gateway.lock().is_ok_and(|store| {
                        prepared.iter().all(|(dl, _, _)| {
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
                    for (idx, (dl, _, _)) in prepared.iter().enumerate() {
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

                // Verify SHA-256 and publish tokenizer.json if present in the torrent.
                if let Some(tok) = &tokenizer_file
                    && let Some(matched) = transfer
                        .matched_files
                        .iter()
                        .find(|m| m.repo_path == tok.path)
                {
                    let staged_tok = transfer.output_dir.join(&matched.relative_path);
                    let tok_ok = match &tok.sha256 {
                        Some(expected) => {
                            crate::torrent::verify_file_sha256(staged_tok.clone(), expected.clone())
                                .await
                                .is_ok()
                        }
                        None => staged_tok.is_file(),
                    };
                    if tok_ok {
                        if let Some((endpoint, remote_dir)) = &remote_ssh {
                            if let Err(err) = crate::joshua::upload_verified_file_to_ssh(
                                endpoint,
                                remote_dir,
                                &folder,
                                "tokenizer.json",
                                &staged_tok,
                            )
                            .await
                            {
                                tracing::warn!(
                                    error = &err as &dyn std::error::Error,
                                    "could not upload OpenFace tokenizer.json over SSH"
                                );
                            }
                        } else {
                            let dest_tok = target_dir.join("tokenizer.json");
                            if !dest_tok.exists()
                                && let Err(err) = publish_file(&staged_tok, &dest_tok, false)
                            {
                                tracing::warn!(
                                    error = &err as &dyn std::error::Error,
                                    "could not publish OpenFace tokenizer.json"
                                );
                            }
                        }
                    }
                }

                // Verify SHA-256 and publish every downloaded GGUF file.
                for (idx, (dl, _, file_name)) in prepared.iter().enumerate() {
                    let matched = &transfer.matched_files[idx];
                    let staged = transfer.output_dir.join(&matched.relative_path);
                    let expected = dl.sha256.clone().ok_or(GatewayError::Integrity)?;
                    let verified =
                        crate::torrent::verify_file_sha256(staged.clone(), expected).await?;
                    let final_len = std::fs::metadata(&staged)
                        .map_err(GatewayError::Partial)?
                        .len();
                    if let Some((endpoint, remote_dir)) = &remote_ssh {
                        crate::joshua::upload_verified_file_to_ssh(
                            endpoint, remote_dir, &folder, file_name, &staged,
                        )
                        .await?;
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

            gateway.torrents.remove(torrent_key, true).await;
            match run_result {
                Ok(()) => {
                    if let Err(err) = gateway.refresh_joshua_instance(instance_id).await {
                        crate::error::handle("refresh_joshua_after_openface_download", &err);
                    }
                }
                Err(error) => {
                    for (dl, _, _) in &prepared {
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
                for (dl, _, _) in &prepared {
                    tokens.remove(&dl.id);
                }
            }
            if let Ok(mut resume) = gateway.download_resume.lock() {
                for (dl, _, _) in &prepared {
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
        let token = tokio_util::sync::CancellationToken::new();
        self.downloads
            .lock()
            .map_err(poisoned("transfer"))?
            .insert(job.id, token.clone());
        let gateway = self.clone();
        // Detached background download task; keeps `.part` on disk when paused,
        // removes it on cancel/failure, and publishes atomically once verified.
        tokio::spawn(async move {
            let _permit = match &limiter {
                Some(sem) => match tokio::select! {
                    p = sem.clone().acquire_owned() => p.ok(),
                    _ = token.cancelled() => None,
                } {
                    Some(p) => Some(p),
                    None => {
                        gateway.finish_http_worker_cleanup(
                            &job,
                            &target_dir,
                            &file_name,
                            Err(GatewayError::DownloadPaused),
                        );
                        return;
                    }
                },
                None => None,
            };

            let result: Result<()> = async {
                if let Some(target) = &joshua
                    && let Some(tokenizer) = &target.tokenizer
                {
                    fetch_tokenizer(
                        tokenizer,
                        &target_dir,
                        target.remote_ssh.as_ref(),
                        &target.folder,
                    )
                    .await?;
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
                    )
                    .await?;
                if let Some(target) = &joshua
                    && let Some((endpoint, remote_dir)) = &target.remote_ssh
                {
                    let staged = target_dir.join(&file_name);
                    let upload = crate::joshua::upload_verified_file_to_ssh(
                        endpoint,
                        remote_dir,
                        &target.folder,
                        &file_name,
                        &staged,
                    )
                    .await;
                    if let Err(err) = std::fs::remove_file(&staged) {
                        tracing::warn!(
                            error = &err as &dyn std::error::Error,
                            "could not remove Joshua staging file"
                        );
                    }
                    upload?;
                }
                Ok(())
            }
            .await;

            let completed_ok = result.is_ok();
            gateway.finish_http_worker_cleanup(&job, &target_dir, &file_name, result);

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
        job: &Download,
        target_dir: &Path,
        file_name: &str,
        result: Result<()>,
    ) {
        let current_state = self.lock().ok().and_then(|store| {
            store
                .state
                .downloads
                .iter()
                .find(|d| d.id == job.id)
                .map(|d| d.state.clone())
        });
        match result {
            Ok(()) => {
                if let Ok(mut resume) = self.download_resume.lock() {
                    resume.remove(&job.id);
                }
            }
            Err(GatewayError::DownloadPaused) => {
                // Keep `.part` and `download_resume` intact so ResumeDownload can continue.
                if current_state == Some(DownloadState::Cancelled) {
                    let part = part_file_path(target_dir, file_name, job.id);
                    if part.exists()
                        && let Err(err) = std::fs::remove_file(&part)
                    {
                        tracing::debug!(id = %job.id, %err, "could not remove cancelled partial file");
                    }
                    if let Ok(mut resume) = self.download_resume.lock() {
                        resume.remove(&job.id);
                    }
                }
            }
            Err(error) => {
                if current_state != Some(DownloadState::Paused) {
                    let part = part_file_path(target_dir, file_name, job.id);
                    if part.exists()
                        && let Err(err) = std::fs::remove_file(&part)
                    {
                        tracing::debug!(id = %job.id, %err, "could not remove failed partial file");
                    }
                    if let Ok(mut resume) = self.download_resume.lock() {
                        resume.remove(&job.id);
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
        }
        if let Ok(mut tokens) = self.downloads.lock() {
            tokens.remove(&job.id);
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
    ) -> Result<()> {
        let part_path = part_file_path(target, file_name, download.id);
        let existing_len = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let validator =
            self.download_resume
                .lock()
                .ok()
                .and_then(|map| match map.get(&download.id) {
                    Some(DownloadResumeSpec::Http { validator, .. }) => validator.clone(),
                    _ => None,
                });

        let response = tokio::select! {
            res = crate::network::public_get_range(
                url,
                (existing_len > 0).then_some(existing_len),
                validator.as_deref(),
            ) => res?,
            _ = token.cancelled() => {
                return Err(self.pause_or_cancel_error(download.id));
            }
        };

        self.transfer_resumable_response(
            download,
            url,
            target,
            file_name,
            overwrite,
            recheck,
            token,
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
                    hasher,
                    existing_len,
                    Some(existing_len),
                );
            }
            // Otherwise restart from byte 0.
            if part_path.exists()
                && let Err(err) = std::fs::remove_file(&part_path)
            {
                tracing::debug!(id = %download.id, %err, "could not remove stale partial file");
            }
            response = crate::network::public_get(url).await?;
        }

        if let Some(new_validator) = response_validator(response.headers())
            && let Ok(mut map) = self.download_resume.lock()
            && let Some(DownloadResumeSpec::Http { validator, .. }) = map.get_mut(&download.id)
        {
            *validator = Some(new_validator);
        }

        let (mut received, total, mut hasher, mut file) =
            if response.status() == reqwest::StatusCode::PARTIAL_CONTENT && existing_len > 0 {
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
                let mut file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .open(&part_path)
                    .await
                    .map_err(GatewayError::Partial)?;
                file.seek(std::io::SeekFrom::End(0))
                    .await
                    .map_err(GatewayError::Partial)?;
                let total =
                    range_total.or_else(|| response.content_length().map(|rem| existing_len + rem));
                (existing_len, total, hasher, file)
            } else {
                let file = tokio::fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .open(&part_path)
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
                chunk = stream.next() => chunk,
                _ = token.cancelled() => {
                    file.sync_all().await.map_err(GatewayError::Partial)?;
                    let err = self.pause_or_cancel_error(download.id);
                    if matches!(err, GatewayError::DownloadPaused)
                        && let Err(update_err) = self.update_download(download.id, |d| {
                            d.received = received;
                        })
                    {
                        crate::error::handle("persist_paused_progress", &update_err);
                    }
                    return Err(err);
                }
            };
            let Some(bytes) = next else {
                break;
            };
            let bytes = bytes.map_err(crate::network::transport)?;
            let state = self
                .lock()?
                .state
                .downloads
                .iter()
                .find(|d| d.id == download.id)
                .map(|d| d.state.clone());
            if state == Some(DownloadState::Paused) {
                file.sync_all().await.map_err(GatewayError::Partial)?;
                if let Err(update_err) = self.update_download(download.id, |d| {
                    d.received = received;
                }) {
                    crate::error::handle("persist_paused_progress", &update_err);
                }
                return Err(GatewayError::DownloadPaused);
            }
            check(
                state != Some(DownloadState::Cancelled),
                GatewayError::DownloadCancelled,
            )?;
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
            download, target, file_name, &part_path, overwrite, recheck, hasher, received, total,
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
        let destination = target.join(file_name);
        publish_file(part_path, &destination, overwrite)?;
        current.received = received;
        if current.total.is_none() {
            current.total = Some(received);
        }
        current.sha256 = Some(digest);
        current.state = DownloadState::Complete;
        let event = current.clone();
        store.persist(Some(EventKind::DownloadChanged(event)))?;
        Ok(())
    }

    fn pause_or_cancel_error(&self, id: Id) -> GatewayError {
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
}
