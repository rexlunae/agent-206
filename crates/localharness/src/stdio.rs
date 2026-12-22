//! Framed `protojson` stdio transport for `agent206 localharness --stdio` (`INT-019`).
//!
//! Supports both 4-byte little-endian length-prefixed framing (matching the
//! `antigravity.localharness` stdio bootstrap convention) and newline-delimited
//! JSON (`NDJSON`), with automatic detection on the first frame so clients using
//! either framing receive matching responses and events.
use crate::bridge::{BridgeConfig, HarnessBackend, SessionBridge};
use crate::proto::{
    DecodedRequest, StructuredError, WireResponse, WireServerMessage, decode_request,
};
use crate::{LocalHarnessError, ensure_unsealed};
use a206_core::Ignore;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf,
};
use tokio::sync::mpsc;

/// Wire framing mode for the stdio transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StdioFraming {
    /// Detect 4-byte LE length prefix vs newline-delimited JSON on the first frame.
    #[default]
    Auto,
    /// 4-byte little-endian unsigned length prefix followed by UTF-8 JSON bytes.
    LengthPrefixedLe,
    /// One UTF-8 JSON document per `\n`-terminated line.
    NewlineDelimited,
}

/// Serve the local harness bridge on this process's standard input and output.
pub async fn serve_stdio<B: HarnessBackend>(
    root: &Path,
    backend: B,
    config: BridgeConfig,
) -> Result<(), LocalHarnessError> {
    ensure_unsealed(root)?;
    serve_io(
        backend,
        ProcessStdin::open(),
        tokio::io::stdout(),
        config,
        StdioFraming::Auto,
    )
    .await
}

/// This process's standard input, read without parking a blocking-pool thread.
///
/// Tokio's `stdin()` blocks a pool thread in `read(2)` that cannot be cancelled,
/// so after `Shutdown` an SDK that keeps its end of the pipe open would hold the
/// runtime (and the process) open. Readiness-based reads leave nothing pending
/// once the reader task is dropped. A regular file cannot be polled; its reads
/// complete at once, so the blocking reader is safe there.
enum ProcessStdin {
    #[cfg(unix)]
    Ready(a206_runtime::service::ReadyStdin),
    Blocking(tokio::io::Stdin),
}

impl ProcessStdin {
    fn open() -> Self {
        #[cfg(unix)]
        match a206_runtime::service::ReadyStdin::open() {
            Ok(ready) => return Self::Ready(ready),
            Err(error) => tracing::debug!(
                error = &error as &dyn std::error::Error,
                "standard input cannot be polled for readiness; using blocking reads"
            ),
        }
        Self::Blocking(tokio::io::stdin())
    }
}

impl AsyncRead for ProcessStdin {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Ready(ready) => Pin::new(ready).poll_read(cx, buf),
            Self::Blocking(stdin) => Pin::new(stdin).poll_read(cx, buf),
        }
    }
}

/// Serve the local harness bridge over arbitrary async streams (stdin/stdout or
/// `tokio::io::duplex` in tests).
pub async fn serve_io<B, R, W>(
    backend: B,
    reader: R,
    mut writer: W,
    config: BridgeConfig,
    initial_framing: StdioFraming,
) -> Result<(), LocalHarnessError>
where
    B: HarnessBackend,
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send,
{
    let (event_tx, mut event_rx) = mpsc::channel::<WireServerMessage>(64);
    let (inbound_tx, mut inbound_rx) =
        mpsc::channel::<(StdioFraming, Result<Vec<u8>, LocalHarnessError>)>(16);

    let max_frame_bytes = config.max_frame_bytes;
    let reader_task = tokio::spawn(async move {
        let mut buf_reader = BufReader::new(reader);
        let mut framing = initial_framing;
        loop {
            match read_frame(&mut buf_reader, &mut framing, max_frame_bytes).await {
                Ok(Some(payload)) => {
                    if inbound_tx.send((framing, Ok(payload))).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    // Main loop may have already exited on shutdown.
                    inbound_tx.send((framing, Err(error))).await.ignore();
                    break;
                }
            }
        }
    });

    let mut bridge = SessionBridge::new(backend, config, event_tx);
    let mut active_framing = match initial_framing {
        StdioFraming::Auto => StdioFraming::LengthPrefixedLe,
        concrete => concrete,
    };
    let mut fatal_error: Option<LocalHarnessError> = None;

    loop {
        tokio::select! {
            outbound = event_rx.recv() => {
                let Some(message) = outbound else {
                    break;
                };
                if let Err(error) = send_message(&mut writer, active_framing, &message, max_frame_bytes).await {
                    if !is_peer_closed(&error) {
                        fatal_error = Some(error);
                    }
                    break;
                }
            }
            inbound = inbound_rx.recv() => {
                let Some((detected_framing, frame_result)) = inbound else {
                    break;
                };
                if detected_framing != StdioFraming::Auto {
                    active_framing = detected_framing;
                }
                let payload = match frame_result {
                    Ok(payload) => payload,
                    Err(error) => {
                        fatal_error = Some(error);
                        break;
                    }
                };
                let response = match decode_request(&payload) {
                    Ok(DecodedRequest::Ok(req)) => bridge.handle_request(req).await,
                    Ok(DecodedRequest::Invalid { id, error }) => WireResponse::err(id, error),
                    Err(LocalHarnessError::MalformedFrame(err)) => WireResponse::err(
                        String::new(),
                        StructuredError::new("malformed_frame", err.to_string()),
                    ),
                    Err(error) => {
                        fatal_error = Some(error);
                        break;
                    }
                };
                let message = WireServerMessage::Response(response);
                if let Err(error) = send_message(&mut writer, active_framing, &message, max_frame_bytes).await {
                    fatal_error = Some(error);
                    break;
                }
                if bridge.shutdown_requested() {
                    break;
                }
            }
        }
    }

    bridge.shutdown().await;
    reader_task.abort();
    // Aborted reader task's JoinError carries no actionable information.
    reader_task.await.ignore();

    // Drain any final events emitted while shutting down turns; a broken pipe
    // here simply means the peer already closed its read end on disconnect.
    while let Ok(message) = event_rx.try_recv() {
        if fatal_error.is_some() {
            break;
        }
        if let Err(error) =
            send_message(&mut writer, active_framing, &message, max_frame_bytes).await
        {
            if !is_peer_closed(&error) {
                fatal_error = Some(error);
            }
            break;
        }
    }

    match fatal_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn is_peer_closed(error: &LocalHarnessError) -> bool {
    matches!(
        error,
        LocalHarnessError::Io(io)
            if matches!(
                io.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::UnexpectedEof
            )
    )
}

/// Read one bounded frame from `reader`, auto-detecting framing when set to
/// [`StdioFraming::Auto`].
///
/// Not cancel-safe: always drive from a dedicated reader task or sequentially.
pub async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    framing: &mut StdioFraming,
    max_frame_bytes: usize,
) -> Result<Option<Vec<u8>>, LocalHarnessError> {
    match *framing {
        StdioFraming::Auto => read_auto_frame(reader, framing, max_frame_bytes).await,
        StdioFraming::LengthPrefixedLe => read_length_prefixed(reader, max_frame_bytes).await,
        StdioFraming::NewlineDelimited => read_newline_delimited(reader, max_frame_bytes).await,
    }
}

/// Bytes inspected before choosing a framing: the width of a length prefix.
const PROBE_BYTES: usize = 4;

/// Pick the framing from the first [`PROBE_BYTES`] bytes of the stream.
///
/// A length prefix is at most 16 MiB, so its high byte is `0x00`, and valid
/// JSON text never contains NUL: any NUL in the probe means length-prefixed.
/// A newline byte alone proves nothing (lengths 9, 10, 13, 32 and 123 start
/// with a whitespace or `{` byte), so the probe is never classified before all
/// four bytes are in. Bytes of a text frame are never consumed past its line
/// terminator, so a leading blank line and a request that arrive in one write
/// both survive.
async fn read_auto_frame<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    framing: &mut StdioFraming,
    max_frame_bytes: usize,
) -> Result<Option<Vec<u8>>, LocalHarnessError> {
    // Bytes taken from short reads while waiting for the full probe.
    let mut pending: Vec<u8> = Vec::with_capacity(PROBE_BYTES);
    loop {
        let available = reader.fill_buf().await.map_err(LocalHarnessError::Io)?;
        if available.is_empty() {
            if pending.is_empty() {
                return Ok(None);
            }
            // Fewer than four bytes before EOF cannot be a length prefix.
            *framing = StdioFraming::NewlineDelimited;
            return read_text_after_probe(reader, pending, max_frame_bytes).await;
        }
        let need = PROBE_BYTES - pending.len();
        if available.len() < need {
            pending.extend_from_slice(available);
            let taken = available.len();
            reader.consume(taken);
            continue;
        }
        let mut header = [0u8; PROBE_BYTES];
        header[..pending.len()].copy_from_slice(&pending);
        header[pending.len()..].copy_from_slice(&available[..need]);
        let looks_like_json_line = !header.contains(&0u8)
            && (header[0] == b'{' || matches!(header[0], b' ' | b'\t' | b'\r' | b'\n'));
        if looks_like_json_line {
            *framing = StdioFraming::NewlineDelimited;
            // The current chunk stays unread so the line reader sees it whole.
            return read_text_after_probe(reader, pending, max_frame_bytes).await;
        }
        reader.consume(need);
        *framing = StdioFraming::LengthPrefixedLe;
        let len = u32::from_le_bytes(header) as usize;
        return read_length_prefixed_body(reader, len, max_frame_bytes).await;
    }
}

/// Read the next text frame of a stream whose first `prefix` bytes were taken
/// while probing for the framing.
async fn read_text_after_probe<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    prefix: Vec<u8>,
    max_frame_bytes: usize,
) -> Result<Option<Vec<u8>>, LocalHarnessError> {
    let mut buf = prefix;
    loop {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let rest = buf.split_off(pos + 1);
            buf.truncate(pos);
            let line = trim_line(&buf);
            if line.is_empty() {
                buf = rest;
                continue;
            }
            if !rest.is_empty() {
                // A line shorter than the probe followed by more bytes in the same
                // short reads cannot be a request; the extra bytes cannot be pushed back.
                return Err(LocalHarnessError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "text frame is followed by more bytes than the framing probe can replay",
                )));
            }
            return Ok(Some(line.to_vec()));
        }
        let reached_eof = read_rest_of_line(reader, &mut buf, max_frame_bytes).await?;
        let line = trim_line(&buf);
        if line.is_empty() {
            return if reached_eof {
                Ok(None)
            } else {
                read_newline_delimited(reader, max_frame_bytes).await
            };
        }
        return Ok(Some(line.to_vec()));
    }
}

async fn read_length_prefixed<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max_frame_bytes: usize,
) -> Result<Option<Vec<u8>>, LocalHarnessError> {
    let mut header = [0u8; 4];
    let mut read = 0usize;
    while read < 4 {
        let n = reader
            .read(&mut header[read..])
            .await
            .map_err(LocalHarnessError::Io)?;
        if n == 0 {
            if read == 0 {
                return Ok(None);
            }
            return Err(LocalHarnessError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated 4-byte frame length header",
            )));
        }
        read += n;
    }
    let len = u32::from_le_bytes(header) as usize;
    read_length_prefixed_body(reader, len, max_frame_bytes).await
}

async fn read_length_prefixed_body<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    len: usize,
    max_frame_bytes: usize,
) -> Result<Option<Vec<u8>>, LocalHarnessError> {
    if len == 0 {
        return Err(LocalHarnessError::EmptyFrame);
    }
    if len > max_frame_bytes {
        return Err(LocalHarnessError::FrameTooLarge {
            size: len,
            max: max_frame_bytes,
        });
    }
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(LocalHarnessError::Io)?;
    Ok(Some(payload))
}

async fn read_newline_delimited<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max_frame_bytes: usize,
) -> Result<Option<Vec<u8>>, LocalHarnessError> {
    loop {
        let mut buf = Vec::new();
        let reached_eof = read_rest_of_line(reader, &mut buf, max_frame_bytes).await?;
        if buf.is_empty() && reached_eof {
            return Ok(None);
        }
        let trimmed = trim_line(&buf);
        if trimmed.is_empty() {
            if reached_eof {
                return Ok(None);
            }
            continue;
        }
        return Ok(Some(trimmed.to_vec()));
    }
}

/// Read up to `\n` (or EOF) into `buf` without ever reading beyond
/// `max_frame_bytes + 1` bytes. Returns `true` if EOF was reached before `\n`.
async fn read_rest_of_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
    max_frame_bytes: usize,
) -> Result<bool, LocalHarnessError> {
    loop {
        let available = reader.fill_buf().await.map_err(LocalHarnessError::Io)?;
        if available.is_empty() {
            return Ok(true);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let line_len = buf.len().saturating_add(pos);
            if line_len > max_frame_bytes {
                reader.consume(pos + 1);
                return Err(LocalHarnessError::FrameTooLarge {
                    size: line_len,
                    max: max_frame_bytes,
                });
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return Ok(false);
        }
        let next_len = buf.len().saturating_add(available.len());
        if next_len > max_frame_bytes {
            let consumed = available.len();
            reader.consume(consumed);
            return Err(LocalHarnessError::FrameTooLarge {
                size: next_len,
                max: max_frame_bytes,
            });
        }
        buf.extend_from_slice(available);
        let consumed = available.len();
        reader.consume(consumed);
    }
}

fn trim_line(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    &bytes[..end]
}

/// Write one bounded frame using the active [`StdioFraming`].
pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    framing: StdioFraming,
    payload: &[u8],
    max_frame_bytes: usize,
) -> Result<(), LocalHarnessError> {
    if payload.len() > max_frame_bytes {
        return Err(LocalHarnessError::FrameTooLarge {
            size: payload.len(),
            max: max_frame_bytes,
        });
    }
    match framing {
        StdioFraming::LengthPrefixedLe | StdioFraming::Auto => {
            let len =
                u32::try_from(payload.len()).map_err(|_| LocalHarnessError::FrameTooLarge {
                    size: payload.len(),
                    max: max_frame_bytes,
                })?;
            writer
                .write_all(&len.to_le_bytes())
                .await
                .map_err(LocalHarnessError::Io)?;
            writer
                .write_all(payload)
                .await
                .map_err(LocalHarnessError::Io)?;
        }
        StdioFraming::NewlineDelimited => {
            writer
                .write_all(payload)
                .await
                .map_err(LocalHarnessError::Io)?;
            writer
                .write_all(b"\n")
                .await
                .map_err(LocalHarnessError::Io)?;
        }
    }
    writer.flush().await.map_err(LocalHarnessError::Io)
}

async fn send_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    framing: StdioFraming,
    message: &WireServerMessage,
    max_frame_bytes: usize,
) -> Result<(), LocalHarnessError> {
    let encoded = serde_json::to_vec(message).map_err(LocalHarnessError::MalformedFrame)?;
    write_frame(writer, framing, &encoded, max_frame_bytes).await
}
