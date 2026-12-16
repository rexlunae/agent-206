//! The `web_download` host call: a public HTTPS `GET` through the SSRF guard
//! in [`crate::network`], streamed into a file in the workspace. The body
//! never passes through the guest. A blocking task owns the file: it stages
//! the temporary file before anything is fetched (so a bad or taken path
//! costs no request), writes the chunks it is sent, and publishes the file
//! only when told the body is complete. Any other end, a failure, a size
//! over the bound, the deadline or the invocation being dropped, removes
//! the temporary file and leaves the path as it was. Replies and failures
//! never carry the URL: links can carry signed tokens.
use super::{
    failure,
    fetch::{MAX_CONTENT_TYPE, fetch_failure},
    workspace::{self, Root},
};
use crate::network::{DownloadError, Net, public_request};
use a206_extensions::abi::{Download, HostErrorCode, HostFailure, HostReply};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{mpsc, oneshot};

/// The most bytes one download writes; a larger body writes nothing.
pub const MAX_DOWNLOAD: u64 = 32 * 1024 * 1024;
/// Chunks in flight between the network and the file.
const QUEUED_CHUNKS: usize = 16;

/// Why the network side stopped sending.
enum Stopped {
    Refused(HostFailure),
    /// The writer stopped first; its own result says why.
    Writer,
}
impl From<HostFailure> for Stopped {
    fn from(failure: HostFailure) -> Self {
        Self::Refused(failure)
    }
}

/// When the writer may still publish: before `by`, and only while the
/// call waits for it.
struct Commit {
    by: std::time::Instant,
    abandoned: Arc<AtomicBool>,
    /// Whether the caller may still write there now.
    permit: Permit,
}
/// Asked at the point of no return whether the grants that let the call
/// write there still hold.
pub(super) type Permit = Box<dyn Fn() -> bool + Send>;
/// Raises its flag when dropped before [`Abandon::finished`].
#[derive(Default)]
struct Abandon(Arc<AtomicBool>, bool);
impl Abandon {
    fn finished(mut self) {
        self.1 = true;
    }
}
impl Drop for Abandon {
    fn drop(&mut self) {
        if !self.1 {
            self.0.store(true, Ordering::SeqCst);
        }
    }
}

/// What the network side tells the writer.
enum Part {
    Chunk(bytes::Bytes),
    /// The whole body was sent: sync and publish it.
    End,
}

pub(super) async fn download(
    net: &dyn Net,
    root: Root,
    url: &str,
    path: String,
    overwrite: bool,
    deadline: tokio::time::Instant,
    permit: Permit,
) -> Result<HostReply, HostFailure> {
    let (parts, received) = mpsc::channel(QUEUED_CHUNKS);
    let (ready, staged) = oneshot::channel();
    // Raised when this call ends without waiting for the writer, so a file
    // still being synced is never published for a call already over.
    let abandon = Abandon::default();
    let commit = Commit {
        by: deadline.into_std(),
        abandoned: Arc::clone(&abandon.0),
        permit,
    };
    let writer =
        tokio::task::spawn_blocking(move || write(root, &path, overwrite, ready, received, commit));
    // A path that can't be written is refused before any request.
    if staged.await.is_err() {
        drop(parts);
        let stopped = joined(writer.await).err();
        return Err(stopped.unwrap_or_else(|| failure(HostErrorCode::Io, "host call failed")));
    }
    let fetched = tokio::time::timeout_at(deadline, send_body(net, url, &parts)).await;
    let (status, content_type, redirected) = match fetched {
        Ok(Ok(head)) => head,
        Ok(Err(Stopped::Refused(refused))) => {
            drop(parts);
            abandoned(writer.await);
            return Err(refused);
        }
        Ok(Err(Stopped::Writer)) => {
            drop(parts);
            let stopped = joined(writer.await).err();
            return Err(stopped.unwrap_or_else(|| failure(HostErrorCode::Io, "host call failed")));
        }
        Err(_) => {
            drop(parts);
            abandoned(writer.await);
            return Err(failure(HostErrorCode::Network, "the download timed out"));
        }
    };
    // A writer that stopped early reports why from its own result below.
    if parts.send(Part::End).await.is_err() {
        tracing::debug!("the download's writer stopped before the end");
    }
    drop(parts);
    let written = joined(writer.await)?;
    abandon.finished();
    Ok(HostReply::Downloaded(Download {
        status,
        content_type,
        bytes: written.0,
        sha256: written.1,
        redirected,
    }))
}

/// Fetch `url` and send its body, bounded, to the writer. Returns the
/// status, content type and whether a redirect was followed.
async fn send_body(
    net: &dyn Net,
    url: &str,
    parts: &mpsc::Sender<Part>,
) -> Result<(u16, Option<String>, bool), Stopped> {
    let any = |_: &str| true;
    let (mut response, redirected) = public_request(url, any, net)
        .await
        .map_err(|e| fetch_failure(&e))?;
    let status = response.status();
    // A plain GET asked for no range: part of a file is never the file.
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(Stopped::Refused(failure(
            HostErrorCode::Network,
            "the server answered with part of the file (206): nothing was written",
        )));
    }
    if !status.is_success() {
        return Err(Stopped::Refused(HostFailure {
            code: if status == reqwest::StatusCode::NOT_FOUND {
                HostErrorCode::NotFound
            } else {
                HostErrorCode::Network
            },
            message: format!(
                "the server answered {}: nothing was written",
                status.as_u16()
            ),
        }));
    }
    if response.content_length().is_some_and(|n| n > MAX_DOWNLOAD) {
        return Err(too_large().into());
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.len() <= MAX_CONTENT_TYPE)
        .map(str::to_owned);
    let mut total: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| fetch_failure(&DownloadError::Transport(e)))?
    {
        total += chunk.len() as u64;
        if total > MAX_DOWNLOAD {
            return Err(too_large().into());
        }
        if parts.send(Part::Chunk(chunk)).await.is_err() {
            return Err(Stopped::Writer);
        }
    }
    Ok((status.as_u16(), content_type, redirected))
}

/// The blocking side: stage, write what arrives, publish on [`Part::End`].
/// Returns the bytes written and their SHA-256.
fn write(
    root: Root,
    path: &str,
    overwrite: bool,
    ready: oneshot::Sender<()>,
    mut received: mpsc::Receiver<Part>,
    commit: Commit,
) -> Result<(u64, String), HostFailure> {
    let (directory, name) = workspace::writable(root, path)?;
    let (staged, file) = workspace::stage_open(&directory, &name, overwrite, false)?;
    let mut file = std::io::BufWriter::new(file);
    if ready.send(()).is_err() {
        return Err(failure(HostErrorCode::Io, "the download was abandoned"));
    }
    let mut hash = Sha256::new();
    let mut written: u64 = 0;
    loop {
        match received.blocking_recv() {
            Some(Part::Chunk(chunk)) => {
                file.write_all(&chunk)
                    .map_err(|e| workspace::io_failure(&e))?;
                hash.update(&chunk);
                written += chunk.len() as u64;
            }
            Some(Part::End) => break,
            // Dropped before the end: the staged file is removed.
            None => return Err(failure(HostErrorCode::Io, "the download did not finish")),
        }
    }
    file.into_inner()
        .map_err(|e| workspace::io_failure(e.error()))?
        .sync_all()
        .map_err(|e| workspace::io_failure(&e))?;
    let _writing = workspace::write_lock();
    // The point of no return: past it the file is published and reported.
    // A call that ended or ran out of time first leaves the path as it was.
    if commit.abandoned.load(Ordering::SeqCst) || std::time::Instant::now() >= commit.by {
        return Err(failure(
            HostErrorCode::Network,
            "the download timed out before it was saved: nothing was written",
        ));
    }
    // Under the write lock, so no grant check of a later write interleaves.
    if !(commit.permit)() {
        return Err(failure(
            HostErrorCode::Denied,
            "permission to write there was withdrawn during the download: nothing was written",
        ));
    }
    staged.publish(None)?;
    Ok((written, crate::instructions::hex(&hash.finalize())))
}

fn joined<T>(
    joined: Result<Result<T, HostFailure>, tokio::task::JoinError>,
) -> Result<T, HostFailure> {
    joined.unwrap_or_else(|error| {
        crate::error::handle("extension_download", &error);
        Err(failure(HostErrorCode::Io, "host call failed"))
    })
}

/// Wait out a writer told to stop: its "did not finish" is expected, and
/// only a task that could not be joined is worth recording.
fn abandoned(joined: Result<Result<(u64, String), HostFailure>, tokio::task::JoinError>) {
    if let Err(error) = joined {
        crate::error::handle("extension_download", &error);
    }
}

fn too_large() -> HostFailure {
    failure(
        HostErrorCode::TooLarge,
        "the download exceeds 32 MiB: nothing was written",
    )
}
