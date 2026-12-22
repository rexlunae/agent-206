//! Standing `GET` SSE stream parser, frame bounding, and notification dispatch
//! for Streamable HTTP MCP servers (`INT-033`).
//!
//! Every SSE stream—both request-scoped response streams and the standing
//! server-initiated `GET` stream—passes through [`BoundedSseBytes`] so an
//! abusive server cannot cause unbounded memory growth by omitting blank-line
//! event delimiters. Reconnection carries `Last-Event-ID` and stops after a
//! bounded number of attempts or on authentication/session/frame errors.
use crate::http::{Answer, Carrier, Exchange, Method};
use bytes::Bytes;
use futures_util::{Stream, StreamExt, stream::BoxStream};
use serde::{Deserialize, Serialize};
use sse_stream::{Error as SseError, Sse, SseStream};
use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// Default maximum bytes permitted in a single SSE event frame before the
/// stream is aborted.
pub const DEFAULT_MAX_SSE_EVENT_BYTES: usize = 8 << 20;

/// Default maximum reconnect attempts for a standing `GET` SSE stream.
pub const DEFAULT_MAX_STANDING_RECONNECTS: u32 = 5;

/// Longest server-requested `retry:` delay honored before reconnecting.
pub const MAX_SSE_RETRY_DELAY: Duration = Duration::from_secs(5);

const EVENT_STREAM: &str = "text/event-stream";

/// Failure while parsing or bounding an SSE event stream (`INT-033`).
#[derive(Debug, thiserror::Error)]
pub enum SseFrameError {
    #[error("SSE event frame exceeded the {limit}-byte limit")]
    FrameTooLarge { limit: usize },
    #[error("SSE event ID is invalid or contains control characters")]
    InvalidEventId,
    #[error("SSE event payload is not valid JSON-RPC")]
    InvalidJson(#[source] serde_json::Error),
    #[error("standing SSE stream returned unexpected content type {found:?}")]
    UnexpectedContentType { found: Option<String> },
    #[error("standing SSE stream was refused with HTTP {status}")]
    HttpStatus { status: u16 },
    #[error("standing SSE session expired (HTTP 404)")]
    SessionExpired,
    #[error("server does not support a standing SSE stream")]
    Unsupported,
    #[error("SSE stream parser failed")]
    Parse(#[source] SseError),
    #[error("carrier exchange failed: {message}")]
    Carrier { message: String },
}

/// Typed server-initiated MCP notifications carried over stdio or standing
/// `GET` SSE streams (`INT-033`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerNotificationEvent {
    ToolsListChanged,
    ResourcesListChanged,
    ResourceUpdated {
        uri: String,
    },
    PromptsListChanged,
    Progress {
        token: String,
        progress: f64,
        total: Option<f64>,
        message: Option<String>,
    },
    LogMessage {
        level: String,
        logger: Option<String>,
        data: serde_json::Value,
    },
    Cancelled {
        request_id: Option<String>,
        reason: Option<String>,
    },
}

/// Validate a server-provided `Last-Event-ID` cursor before placing it in an
/// HTTP header. Rejects empty strings, overly long IDs, and any non-visible
/// ASCII / control characters (preventing header injection).
pub fn validate_event_id(id: &str) -> Result<(), SseFrameError> {
    if id.is_empty() || id.len() > 1024 {
        return Err(SseFrameError::InvalidEventId);
    }
    if !id.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(SseFrameError::InvalidEventId);
    }
    Ok(())
}

/// Parse one JSON-RPC 2.0 server notification payload from an SSE `data:` frame.
///
/// Empty or whitespace-only priming/keepalive events return `Ok(None)`.
/// Non-notification JSON-RPC messages (responses, server requests) or unknown
/// notification methods also return `Ok(None)` so callers can handle them on
/// their own path without breaking the stream.
pub fn parse_notification_event(
    data: &str,
) -> Result<Option<ServerNotificationEvent>, SseFrameError> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).map_err(SseFrameError::InvalidJson)?;
    // JSON-RPC notifications have a `method` and no `id`.
    if value.get("id").is_some() {
        return Ok(None);
    }
    let Some(method) = value.get("method").and_then(serde_json::Value::as_str) else {
        return Ok(None);
    };
    let params = value.get("params");
    let event = match method {
        "notifications/tools/list_changed" => ServerNotificationEvent::ToolsListChanged,
        "notifications/resources/list_changed" => ServerNotificationEvent::ResourcesListChanged,
        "notifications/resources/updated" => {
            let uri = params
                .and_then(|p| p.get("uri"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if uri.is_empty() {
                return Ok(None);
            }
            ServerNotificationEvent::ResourceUpdated { uri }
        }
        "notifications/prompts/list_changed" => ServerNotificationEvent::PromptsListChanged,
        "notifications/progress" => {
            let Some(params) = params else {
                return Ok(None);
            };
            let token = match params.get("progressToken") {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Number(n)) => n.to_string(),
                _ => return Ok(None),
            };
            let Some(progress) = params
                .get("progress")
                .and_then(serde_json::Value::as_f64)
                .filter(|v| v.is_finite())
            else {
                return Ok(None);
            };
            let total = params
                .get("total")
                .and_then(serde_json::Value::as_f64)
                .filter(|v| v.is_finite());
            let message = params
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            ServerNotificationEvent::Progress {
                token,
                progress,
                total,
                message,
            }
        }
        "notifications/message" => {
            let Some(params) = params else {
                return Ok(None);
            };
            let level = params
                .get("level")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("info")
                .to_owned();
            let logger = params
                .get("logger")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let data = params
                .get("data")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            ServerNotificationEvent::LogMessage {
                level,
                logger,
                data,
            }
        }
        "notifications/cancelled" => {
            let request_id = params.and_then(|p| p.get("requestId")).and_then(|id| {
                id.as_str()
                    .map(str::to_owned)
                    .or_else(|| id.as_i64().map(|n| n.to_string()))
            });
            let reason = params
                .and_then(|p| p.get("reason"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            ServerNotificationEvent::Cancelled { request_id, reason }
        }
        _ => return Ok(None),
    };
    Ok(Some(event))
}

/// Byte-stream adapter that bounds each SSE event frame to `max_event_bytes`.
///
/// Tracks consecutive bytes since the last SSE event boundary (a blank line:
/// `\n\n`, `\r\n\r\n`, or `\r\r`). Once a frame exceeds `max_event_bytes`, the
/// stream yields [`SseFrameError::FrameTooLarge`] and terminates.
pub struct BoundedSseBytes<S> {
    inner: S,
    max_event_bytes: usize,
    frame_bytes: usize,
    /// Trailing newline state across chunks for detecting blank-line boundaries.
    newline_state: NewlineState,
    failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewlineState {
    None,
    /// Saw `\r`; a following `\n` completes one CRLF line ending.
    Cr,
    /// Completed one line ending (`\n` or `\r\n`); another line ending means
    /// an empty line (SSE event boundary).
    LineEnd,
    /// Completed one line ending and saw `\r` of the blank line.
    LineEndCr,
}

/// Error yielded by [`BoundedSseBytes`].
#[derive(Debug, thiserror::Error)]
pub enum BoundedBytesError<E> {
    #[error("SSE frame bound exceeded")]
    Frame(#[source] SseFrameError),
    #[error(transparent)]
    Inner(E),
}

impl<S> BoundedSseBytes<S> {
    pub fn new(inner: S, max_event_bytes: usize) -> Self {
        Self {
            inner,
            max_event_bytes,
            frame_bytes: 0,
            newline_state: NewlineState::None,
            failed: false,
        }
    }

    fn inspect_chunk(&mut self, chunk: &[u8]) -> Result<(), SseFrameError> {
        for &byte in chunk {
            self.frame_bytes += 1;
            if self.frame_bytes > self.max_event_bytes {
                self.failed = true;
                return Err(SseFrameError::FrameTooLarge {
                    limit: self.max_event_bytes,
                });
            }
            self.newline_state = match (self.newline_state, byte) {
                (NewlineState::None, b'\r') => NewlineState::Cr,
                (NewlineState::None, b'\n') => NewlineState::LineEnd,
                (NewlineState::Cr, b'\n') => NewlineState::LineEnd,
                (NewlineState::Cr, b'\r') => {
                    // `\r\r` is an empty line boundary.
                    self.frame_bytes = 0;
                    NewlineState::None
                }
                (NewlineState::LineEnd, b'\r') => NewlineState::LineEndCr,
                (NewlineState::LineEnd, b'\n') | (NewlineState::LineEndCr, b'\n') => {
                    // Blank line ends the SSE event frame.
                    self.frame_bytes = 0;
                    NewlineState::None
                }
                (NewlineState::LineEndCr, b'\r') => {
                    self.frame_bytes = 0;
                    NewlineState::Cr
                }
                _ => NewlineState::None,
            };
        }
        Ok(())
    }
}

impl<S, E> Stream for BoundedSseBytes<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    type Item = Result<Bytes, BoundedBytesError<E>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.failed {
            return Poll::Ready(None);
        }
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(err))) => {
                self.failed = true;
                Poll::Ready(Some(Err(BoundedBytesError::Inner(err))))
            }
            Poll::Ready(Some(Ok(chunk))) => match self.inspect_chunk(&chunk) {
                Ok(()) => Poll::Ready(Some(Ok(chunk))),
                Err(err) => Poll::Ready(Some(Err(BoundedBytesError::Frame(err)))),
            },
        }
    }
}

/// Convert a raw byte stream into a bounded [`Sse`] event stream enforcing
/// `max_event_bytes` per SSE event frame (`INT-033`).
pub fn bounded_sse_stream<E: std::error::Error + Send + Sync + 'static>(
    body: BoxStream<'static, Result<Bytes, E>>,
    max_event_bytes: usize,
) -> BoxStream<'static, Result<Sse, SseError>> {
    SseStream::from_bytes_stream(BoundedSseBytes::new(body, max_event_bytes)).boxed()
}

/// Configuration for opening a standing `GET` SSE stream over a [`Carrier`].
#[derive(Debug, Clone)]
pub struct StandingSseConfig {
    pub url: String,
    pub session_id: Option<String>,
    pub protocol_version: Option<String>,
    pub last_event_id: Option<String>,
    pub max_event_bytes: usize,
    pub max_reconnects: u32,
    pub max_retry_delay: Duration,
}

impl StandingSseConfig {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            session_id: None,
            protocol_version: None,
            last_event_id: None,
            max_event_bytes: DEFAULT_MAX_SSE_EVENT_BYTES,
            max_reconnects: DEFAULT_MAX_STANDING_RECONNECTS,
            max_retry_delay: MAX_SSE_RETRY_DELAY,
        }
    }
}

/// One received frame from a standing `GET` SSE stream.
#[derive(Debug, Clone, PartialEq)]
pub struct StandingSseEvent {
    pub id: Option<String>,
    pub event: Option<String>,
    pub data: String,
    pub notification: Option<ServerNotificationEvent>,
}

/// A standing `GET` SSE notification client that tracks `Last-Event-ID`,
/// enforces bounded frame sizes, and reconnects on stream drop up to
/// `max_reconnects` (`INT-033`).
pub struct StandingSseClient<C> {
    carrier: Arc<C>,
    config: StandingSseConfig,
    stop: CancellationToken,
    last_event_id: Option<String>,
    retry_ms: Option<u64>,
    reconnects: u32,
    stream: Option<BoxStream<'static, Result<Sse, SseError>>>,
}

impl<C: Carrier> StandingSseClient<C> {
    /// Open the initial standing `GET` SSE stream.
    ///
    /// Returns `Err(SseFrameError::Unsupported)` if the server answers HTTP 405
    /// or a non-SSE 2xx response on the initial standing `GET`.
    pub async fn connect(
        carrier: Arc<C>,
        config: StandingSseConfig,
        stop: CancellationToken,
    ) -> Result<Self, SseFrameError> {
        if let Some(id) = &config.last_event_id {
            validate_event_id(id)?;
        }
        let last_event_id = config.last_event_id.clone();
        let stream = open_get_stream(&carrier, &config, last_event_id.as_deref(), &stop).await?;
        Ok(Self {
            carrier,
            config,
            stop,
            last_event_id,
            retry_ms: None,
            reconnects: 0,
            stream: Some(stream),
        })
    }

    /// Most recent `Last-Event-ID` cursor seen on this stream.
    pub fn last_event_id(&self) -> Option<&str> {
        self.last_event_id.as_deref()
    }

    /// Number of reconnects performed since [`Self::connect`].
    pub fn reconnects(&self) -> u32 {
        self.reconnects
    }

    /// Receive the next non-empty SSE event, reconnecting with `Last-Event-ID`
    /// when the server closes the stream cleanly or drops the connection.
    ///
    /// Returns `Ok(None)` when stopped/cancelled or when reconnects are
    /// exhausted after a clean close with no resume cursor.
    pub async fn next_event(&mut self) -> Result<Option<StandingSseEvent>, SseFrameError> {
        loop {
            if self.stop.is_cancelled() {
                return Ok(None);
            }
            let Some(stream) = self.stream.as_mut() else {
                return Ok(None);
            };
            let next = tokio::select! {
                biased;
                () = self.stop.cancelled() => {
                    self.stream = None;
                    return Ok(None);
                }
                item = stream.next() => item,
            };
            match next {
                Some(Ok(sse)) => {
                    if let Some(id) = sse.id.as_deref()
                        && !id.is_empty()
                    {
                        validate_event_id(id)?;
                        self.last_event_id = Some(id.to_owned());
                    }
                    if let Some(retry) = sse.retry {
                        self.retry_ms = Some(retry);
                    }
                    let data = sse.data.unwrap_or_default();
                    if data.trim().is_empty() {
                        continue;
                    }
                    let notification = parse_notification_event(&data)?;
                    return Ok(Some(StandingSseEvent {
                        id: sse.id,
                        event: sse.event,
                        data,
                        notification,
                    }));
                }
                Some(Err(err)) => {
                    self.stream = None;
                    // Oversized frames are protocol violations and must never be retried.
                    if let Some(frame_err) = extract_frame_error(&err) {
                        return Err(frame_err);
                    }
                    if !self.try_reconnect().await? {
                        return Err(SseFrameError::Parse(err));
                    }
                }
                None => {
                    self.stream = None;
                    if !self.try_reconnect().await? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    async fn try_reconnect(&mut self) -> Result<bool, SseFrameError> {
        let Some(cursor) = self.last_event_id.clone() else {
            return Ok(false);
        };
        if self.reconnects >= self.config.max_reconnects || self.stop.is_cancelled() {
            return Ok(false);
        }
        self.reconnects += 1;
        if let Some(retry_ms) = self.retry_ms {
            let delay = Duration::from_millis(retry_ms).min(self.config.max_retry_delay);
            tokio::select! {
                () = self.stop.cancelled() => return Ok(false),
                () = tokio::time::sleep(delay) => {}
            }
        }
        let stream =
            open_get_stream(&self.carrier, &self.config, Some(&cursor), &self.stop).await?;
        self.stream = Some(stream);
        Ok(true)
    }
}

fn extract_frame_error(err: &SseError) -> Option<SseFrameError> {
    let SseError::Body(cause) = err else {
        return None;
    };
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(cause.as_ref());
    while let Some(link) = current {
        if let Some(SseFrameError::FrameTooLarge { limit }) = link.downcast_ref::<SseFrameError>() {
            return Some(SseFrameError::FrameTooLarge { limit: *limit });
        }
        current = link.source();
    }
    None
}

async fn open_get_stream<C: Carrier>(
    carrier: &Arc<C>,
    config: &StandingSseConfig,
    last_event_id: Option<&str>,
    stop: &CancellationToken,
) -> Result<BoxStream<'static, Result<Sse, SseError>>, SseFrameError> {
    let mut headers = vec![("accept".to_owned(), EVENT_STREAM.to_owned())];
    if let Some(version) = &config.protocol_version {
        headers.push(("mcp-protocol-version".to_owned(), version.clone()));
    }
    if let Some(id) = last_event_id {
        validate_event_id(id)?;
        headers.push(("last-event-id".to_owned(), id.to_owned()));
    }
    let answer: Answer<C::Error> = tokio::select! {
        biased;
        () = stop.cancelled() => return Err(SseFrameError::Unsupported),
        res = carrier.send(Exchange {
            method: Method::Get,
            url: config.url.clone(),
            session: config.session_id.clone(),
            headers,
            body: None,
        }) => res.map_err(|err| SseFrameError::Carrier { message: err.to_string() })?,
    };
    match (answer.status, answer.content_type.as_deref()) {
        (405, _) => Err(SseFrameError::Unsupported),
        (404, _) if config.session_id.is_some() => Err(SseFrameError::SessionExpired),
        (status, _) if !(200..300).contains(&status) => Err(SseFrameError::HttpStatus { status }),
        (_, Some(EVENT_STREAM)) => {
            let body = answer
                .body
                .take_until(stop.clone().cancelled_owned())
                .boxed();
            Ok(bounded_sse_stream(body, config.max_event_bytes))
        }
        // A server returning an empty 200 without text/event-stream on a standing
        // GET without Last-Event-ID is treated as not offering standing SSE.
        (_, None) if last_event_id.is_none() => Err(SseFrameError::Unsupported),
        (_, other) => Err(SseFrameError::UnexpectedContentType {
            found: other.map(str::to_owned),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::future::BoxFuture;
    use std::sync::Mutex;

    #[derive(Debug, thiserror::Error)]
    #[error("mock carrier failure")]
    struct MockErr;

    struct MockSseCarrier {
        responses: Mutex<Vec<Answer<MockErr>>>,
        seen: Mutex<Vec<Exchange>>,
    }

    impl MockSseCarrier {
        fn new(responses: Vec<Answer<MockErr>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses),
                seen: Mutex::new(Vec::new()),
            })
        }

        fn seen(&self) -> Vec<Exchange> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Carrier for MockSseCarrier {
        type Error = MockErr;
        fn send(&self, exchange: Exchange) -> BoxFuture<'static, Result<Answer<MockErr>, MockErr>> {
            self.seen.lock().unwrap().push(exchange);
            let answer = self.responses.lock().unwrap().remove(0);
            Box::pin(async move { Ok(answer) })
        }
    }

    fn sse_answer(chunks: Vec<&'static [u8]>) -> Answer<MockErr> {
        Answer {
            status: 200,
            content_type: Some(EVENT_STREAM.to_owned()),
            session: None,
            body: futures_util::stream::iter(
                chunks
                    .into_iter()
                    .map(|chunk| Ok(Bytes::from_static(chunk))),
            )
            .boxed(),
        }
    }

    /// INT-033: Standing GET SSE framing, notification parsing, and Last-Event-ID resume.
    #[tokio::test]
    async fn standing_sse_resumes_with_last_event_id_and_dispatches_notifications() {
        let first = sse_answer(vec![
            b"id: evt-1\nretry: 1\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
            b"id: evt-2\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progressToken\":\"t1\",\"progress\":0.5,\"total\":1.0,\"message\":\"halfway\"}}\n\n",
        ]);
        let second = sse_answer(vec![
            b"id: evt-3\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/resources/list_changed\"}\n\n",
            b"id: evt-4\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/prompts/list_changed\"}\n\n",
            b"id: evt-5\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"level\":\"warning\",\"logger\":\"srv\",\"data\":\"disk low\"}}\n\n",
        ]);
        // Third reconnect returns 405 to end cleanly.
        let end = Answer {
            status: 405,
            content_type: None,
            session: None,
            body: futures_util::stream::empty().boxed(),
        };
        let carrier = MockSseCarrier::new(vec![first, second, end]);
        let mut config = StandingSseConfig::new("https://mcp.example/mcp");
        config.session_id = Some("sess-1".into());
        config.max_reconnects = 1;

        let mut client =
            StandingSseClient::connect(carrier.clone(), config, CancellationToken::new())
                .await
                .unwrap();

        let mut received = Vec::new();
        while let Some(evt) = client.next_event().await.unwrap() {
            received.push(evt.notification.unwrap());
        }

        assert_eq!(
            received,
            vec![
                ServerNotificationEvent::ToolsListChanged,
                ServerNotificationEvent::Progress {
                    token: "t1".into(),
                    progress: 0.5,
                    total: Some(1.0),
                    message: Some("halfway".into()),
                },
                ServerNotificationEvent::ResourcesListChanged,
                ServerNotificationEvent::PromptsListChanged,
                ServerNotificationEvent::LogMessage {
                    level: "warning".into(),
                    logger: Some("srv".into()),
                    data: serde_json::json!("disk low"),
                },
            ]
        );
        assert_eq!(client.last_event_id(), Some("evt-5"));
        assert_eq!(client.reconnects(), 1);

        let seen = carrier.seen();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].method, Method::Get);
        assert!(
            !seen[0]
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("last-event-id"))
        );
        assert!(
            seen[1]
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("last-event-id") && v == "evt-2"),
            "expected resume cursor evt-2, got {:?}",
            seen[1].headers
        );
    }

    /// INT-033: Oversized SSE event frames are rejected immediately without retrying.
    #[tokio::test]
    async fn oversized_sse_frame_is_rejected() {
        let oversized = vec![b'a'; 256];
        let body =
            futures_util::stream::iter(vec![Ok::<Bytes, MockErr>(Bytes::from(oversized))]).boxed();
        let carrier = MockSseCarrier::new(vec![Answer {
            status: 200,
            content_type: Some(EVENT_STREAM.to_owned()),
            session: None,
            body,
        }]);
        let mut config = StandingSseConfig::new("https://mcp.example/mcp");
        config.max_event_bytes = 64;

        let mut client =
            StandingSseClient::connect(carrier.clone(), config, CancellationToken::new())
                .await
                .unwrap();
        let err = client.next_event().await.unwrap_err();
        assert!(
            matches!(err, SseFrameError::FrameTooLarge { limit: 64 }),
            "expected FrameTooLarge, got {err:?}"
        );
        assert_eq!(
            carrier.seen().len(),
            1,
            "oversized frame must not trigger reconnect"
        );
    }

    /// INT-033: Invalid event IDs (control chars / CRLF injection) are rejected.
    #[test]
    fn rejects_invalid_event_ids() {
        assert!(validate_event_id("evt-123").is_ok());
        assert!(validate_event_id("").is_err());
        assert!(validate_event_id("bad\r\nX-Injected: 1").is_err());
        assert!(validate_event_id("has space").is_err());
    }
}
