//! MCP's Streamable HTTP transport over a carrier the gateway supplies. The
//! client never makes a connection itself: each exchange is handed to a
//! [`Carrier`], which in Agent 206 is the vault broker, so a server's
//! credential is attached there and never reaches this process (INT-031,
//! INT-033).
use crate::sse::{
    DEFAULT_MAX_SSE_EVENT_BYTES, DEFAULT_MAX_STANDING_RECONNECTS, MAX_SSE_RETRY_DELAY,
    bounded_sse_stream, validate_event_id,
};
pub use bytes::Bytes;
use futures_util::{StreamExt, future::BoxFuture, stream::BoxStream};
use http::{HeaderName, HeaderValue};
use rmcp::{
    model::{ClientJsonRpcMessage, ClientRequest, RequestId, ServerJsonRpcMessage},
    transport::{
        common::client_side_sse::SseRetryPolicy,
        streamable_http_client::{
            StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
        },
    },
};
use sse_stream::{Error as SseError, Sse};
use std::{borrow::Cow, collections::HashMap, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// The HTTP method of one exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Post,
    Get,
    Delete,
}

/// One HTTP exchange of the transport, for the carrier to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub method: Method,
    pub url: String,
    /// The `Mcp-Session-Id` the server assigned, once it has.
    pub session: Option<String>,
    /// Further headers MCP defines: `MCP-Protocol-Version`, other `Mcp-`
    /// headers of newer protocol versions, and `Last-Event-ID`.
    pub headers: Vec<(String, String)>,
    /// One JSON-RPC message, for `Post` only.
    pub body: Option<Vec<u8>>,
}

/// What the server answered. Unsuccessful answers carry no body: the
/// carrier never relays one, since it may echo a credential.
pub struct Answer<E> {
    pub status: u16,
    /// The media type, lowercase and without parameters.
    pub content_type: Option<String>,
    pub session: Option<String>,
    pub body: BoxStream<'static, Result<Bytes, E>>,
}

/// Sends exchanges for the client.
pub trait Carrier: Send + Sync + 'static {
    /// Why an exchange could not be completed.
    type Error: std::error::Error + Send + Sync + 'static;
    fn send(
        &self,
        exchange: Exchange,
    ) -> BoxFuture<'static, Result<Answer<Self::Error>, Self::Error>>;
}

/// A [`StreamableHttpClient`] that sends every exchange through a carrier.
///
/// Supports both request-scoped SSE responses (resumed up to [`MAX_RESUMES`]
/// times with `Last-Event-ID`) and standing `GET` SSE streams for
/// server-initiated notifications and policy-gated requests (`INT-033`).
/// Every SSE frame is bounded by `max_sse_event_bytes`.
pub struct HttpClient<C> {
    carrier: Arc<C>,
    /// Ends every exchange still open, when the session never started.
    stop: CancellationToken,
    max_sse_event_bytes: usize,
}

impl<C> Clone for HttpClient<C> {
    fn clone(&self) -> Self {
        Self {
            carrier: self.carrier.clone(),
            stop: self.stop.clone(),
            max_sse_event_bytes: self.max_sse_event_bytes,
        }
    }
}

/// Most times one response stream is resumed before its result.
const MAX_RESUMES: u32 = 5;
/// Longest wait a server's `retry` field may ask for before a resume.
const MAX_RETRY: Duration = Duration::from_secs(5);

/// Bounded reconnect policy used by rmcp's standing `GET` SSE stream (`INT-033`).
/// POST response streams clear `id`/`retry` in [`HttpClient::resuming`] so
/// rmcp never retries them a second time.
#[derive(Debug, Clone, Copy)]
struct BoundedStandingRetry {
    max_reconnects: usize,
    base_delay: Duration,
    max_delay: Duration,
}

impl Default for BoundedStandingRetry {
    fn default() -> Self {
        Self {
            max_reconnects: DEFAULT_MAX_STANDING_RECONNECTS as usize,
            base_delay: Duration::from_millis(50),
            max_delay: MAX_SSE_RETRY_DELAY,
        }
    }
}

impl SseRetryPolicy for BoundedStandingRetry {
    fn retry(&self, current_times: usize) -> Option<Duration> {
        if current_times >= self.max_reconnects {
            return None;
        }
        let mult = 2u32.saturating_pow(current_times as u32);
        Some(self.base_delay.saturating_mul(mult).min(self.max_delay))
    }
}

impl<C: Carrier> HttpClient<C> {
    /// A client whose exchanges `stop` ends: rmcp's transport does not
    /// abandon an exchange of a session that failed to start, so the
    /// caller cancels `stop` then.
    pub fn new(carrier: Arc<C>, stop: CancellationToken) -> Self {
        Self::with_max_sse_event_bytes(carrier, stop, DEFAULT_MAX_SSE_EVENT_BYTES)
    }

    /// Like [`Self::new`], enforcing a custom per-event SSE byte bound.
    pub fn with_max_sse_event_bytes(
        carrier: Arc<C>,
        stop: CancellationToken,
        max_sse_event_bytes: usize,
    ) -> Self {
        Self {
            carrier,
            stop,
            max_sse_event_bytes,
        }
    }

    /// The answer's body, ended when `stop` is cancelled.
    fn bounded(&self, answer: Answer<C::Error>) -> Answer<C::Error> {
        Answer {
            body: answer
                .body
                .take_until(self.stop.clone().cancelled_owned())
                .boxed(),
            ..answer
        }
    }

    /// The events of a response to request `id`, resumed with
    /// `Last-Event-ID` when the server ends the stream before the response
    /// arrives. This is the only place a response stream is resumed:
    /// [`connect`] turns rmcp's own reconnecting off, so [`MAX_RESUMES`]
    /// bounds every request, initialization included.
    fn resuming(
        &self,
        events: BoxStream<'static, Result<Sse, SseError>>,
        uri: Arc<str>,
        session: Option<Arc<str>>,
        headers: HashMap<HeaderName, HeaderValue>,
        id: RequestId,
    ) -> BoxStream<'static, Result<Sse, SseError>> {
        struct Resume<C> {
            client: HttpClient<C>,
            events: Option<BoxStream<'static, Result<Sse, SseError>>>,
            uri: Arc<str>,
            session: Option<Arc<str>>,
            headers: HashMap<HeaderName, HeaderValue>,
            id: RequestId,
            last: Option<String>,
            retry: Option<u64>,
            answered: bool,
            resumes: u32,
        }
        let resume = Resume {
            client: self.clone(),
            events: Some(events),
            uri,
            session,
            headers,
            id,
            last: None,
            retry: None,
            answered: false,
            resumes: 0,
        };
        futures_util::stream::unfold(resume, |mut resume| async move {
            loop {
                let events = resume.events.as_mut()?;
                let ended = match events.next().await {
                    Some(Ok(event)) => {
                        if let Some(id) = &event.id {
                            resume.last = Some(id.clone());
                        }
                        resume.retry = event.retry.or(resume.retry);
                        resume.answered |= answers(&event, &resume.id);
                        // rmcp sees no cursor, so it never resumes the
                        // stream again after this one ends.
                        let event = Sse {
                            id: None,
                            retry: None,
                            ..event
                        };
                        return Some((Ok(event), resume));
                    }
                    Some(Err(error)) => Some(error),
                    None => None,
                };
                resume.events = None;
                let last = match (&resume.last, resume.answered) {
                    (Some(last), false) if resume.resumes < MAX_RESUMES => last.clone(),
                    // Answered, never resumable or resumed enough: the
                    // stream ends as the server ended it.
                    _ => return ended.map(|error| (Err(error), resume)),
                };
                resume.resumes += 1;
                if let Some(retry) = resume.retry {
                    tokio::time::sleep(Duration::from_millis(retry).min(MAX_RETRY)).await;
                }
                match resume
                    .client
                    .get_stream(
                        resume.uri.clone(),
                        resume.session.clone(),
                        Some(last),
                        None,
                        resume.headers.clone(),
                    )
                    .await
                {
                    Ok(events) => resume.events = Some(events),
                    // A stream that ended cleanly ends with why it could
                    // not be resumed, so the caller learns the cause.
                    Err(error) => {
                        let failure = match ended {
                            Some(ended) => {
                                tracing::warn!(
                                    error = &error as &dyn std::error::Error,
                                    "an MCP response stream could not be resumed"
                                );
                                ended
                            }
                            None => SseError::Body(Box::new(error)),
                        };
                        return Some((Err(failure), resume));
                    }
                }
            }
        })
        .boxed()
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        session: Option<&str>,
        headers: HashMap<HeaderName, HeaderValue>,
        body: Option<Vec<u8>>,
    ) -> Result<Answer<C::Error>, StreamableHttpError<C::Error>> {
        let headers = headers
            .into_iter()
            .map(|(name, value)| {
                let value = value.to_str().map_err(|_| {
                    StreamableHttpError::UnexpectedServerResponse(Cow::Borrowed(
                        "an MCP header value is not visible ASCII",
                    ))
                })?;
                Ok((name.as_str().to_owned(), value.to_owned()))
            })
            .collect::<Result<_, StreamableHttpError<C::Error>>>()?;
        // Ending a session is not stopped with the start that failed:
        // rmcp sends it after the failure, under its own time limit.
        let stoppable = method != Method::Delete;
        let sent = self.carrier.send(Exchange {
            method,
            url: uri.to_owned(),
            session: session.map(str::to_owned),
            headers,
            body,
        });
        let stopped = async {
            if stoppable {
                self.stop.cancelled().await
            } else {
                std::future::pending().await
            }
        };
        tokio::select! {
            answer = sent => Ok(self.bounded(answer.map_err(StreamableHttpError::Client)?)),
            () = stopped => Err(StreamableHttpError::TransportChannelClosed),
        }
    }
}

/// The response to request `id` that `events` carries, or why it carries
/// none.
async fn response_in<E: std::error::Error + Send + Sync + 'static>(
    mut events: BoxStream<'static, Result<Sse, SseError>>,
    id: &RequestId,
) -> Result<ServerJsonRpcMessage, StreamableHttpError<E>> {
    while let Some(event) = events.next().await {
        let event = match event {
            Ok(event) => event,
            Err(SseError::Body(cause)) => {
                return Err(match cause.downcast::<StreamableHttpError<E>>() {
                    Ok(cause) => *cause,
                    Err(cause) => StreamableHttpError::Sse(SseError::Body(cause)),
                });
            }
            Err(error) => return Err(StreamableHttpError::Sse(error)),
        };
        if answers(&event, id) {
            return Ok(serde_json::from_str(
                event.data.as_deref().unwrap_or_default(),
            )?);
        }
    }
    Err(StreamableHttpError::UnexpectedServerResponse(
        Cow::Borrowed("the server ended the response stream without a response"),
    ))
}

/// Whether `event` carries the response to request `id`. A server may
/// echo a numeric ID as a string, which rmcp accepts too.
fn answers(event: &Sse, id: &RequestId) -> bool {
    #[derive(serde::Deserialize)]
    struct Reply {
        id: Option<RequestId>,
        result: Option<serde::de::IgnoredAny>,
        error: Option<serde::de::IgnoredAny>,
    }
    let Some(data) = &event.data else {
        return false;
    };
    let Ok(reply) = serde_json::from_str::<Reply>(data) else {
        return false;
    };
    let same = match (id, &reply.id) {
        (_, None) => false,
        (RequestId::Number(sent), Some(RequestId::String(echoed))) => {
            echoed.parse::<i64>().ok() == Some(*sent)
        }
        (sent, Some(echoed)) => sent == echoed,
    };
    same && (reply.result.is_some() || reply.error.is_some())
}

/// An unsuccessful status, as the transport understands it.
fn refused<E: std::error::Error + Send + Sync + 'static>(
    status: u16,
    session_attached: bool,
) -> StreamableHttpError<E> {
    match status {
        404 if session_attached => StreamableHttpError::SessionExpired,
        401 | 403 => StreamableHttpError::UnexpectedServerResponse(Cow::Owned(format!(
            "HTTP {status}: the server refused the request's credential"
        ))),
        _ => StreamableHttpError::UnexpectedServerResponse(Cow::Owned(format!("HTTP {status}"))),
    }
}

fn events<E: std::error::Error + Send + Sync + 'static>(
    body: BoxStream<'static, Result<Bytes, E>>,
    max_sse_event_bytes: usize,
) -> BoxStream<'static, Result<Sse, SseError>> {
    bounded_sse_stream(body, max_sse_event_bytes)
}

async fn collect<E: std::error::Error + Send + Sync + 'static>(
    mut body: BoxStream<'static, Result<Bytes, E>>,
) -> Result<Vec<u8>, StreamableHttpError<E>> {
    let mut bytes = vec![];
    while let Some(part) = body.next().await {
        bytes.extend_from_slice(&part.map_err(StreamableHttpError::Client)?);
    }
    Ok(bytes)
}

const EVENT_STREAM: &str = "text/event-stream";
const JSON: &str = "application/json";

impl<C: Carrier> StreamableHttpClient for HttpClient<C> {
    type Error = C::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let body = serde_json::to_vec(&message)?;
        let answer = self
            .send(
                Method::Post,
                &uri,
                session_id.as_deref(),
                custom_headers.clone(),
                Some(body),
            )
            .await?;
        if matches!(answer.status, 202 | 204) {
            return Ok(StreamableHttpPostResponse::Accepted);
        }
        if !(200..300).contains(&answer.status) {
            return Err(refused(answer.status, session_id.is_some()));
        }
        let only_acknowledged = !matches!(message, ClientJsonRpcMessage::Request(_));
        match answer.content_type.as_deref() {
            Some(EVENT_STREAM) => {
                let events = events(answer.body, self.max_sse_event_bytes);
                let events = match &message {
                    ClientJsonRpcMessage::Request(request) => {
                        let session = answer
                            .session
                            .as_deref()
                            .map(Arc::from)
                            .or(session_id.clone());
                        let id = request.id.clone();
                        let events =
                            self.resuming(events, uri.clone(), session, custom_headers, id.clone());
                        if matches!(request.request, ClientRequest::InitializeRequest(_)) {
                            // rmcp reports a failed initialization stream
                            // without its cause; a failed post keeps it.
                            let response = response_in::<C::Error>(events, &id).await?;
                            return Ok(StreamableHttpPostResponse::Json(response, answer.session));
                        }
                        events
                    }
                    _ => events,
                };
                Ok(StreamableHttpPostResponse::Sse(events, answer.session))
            }
            Some(JSON) => {
                let body = collect(answer.body).await?;
                if body.is_empty() && only_acknowledged {
                    return Ok(StreamableHttpPostResponse::Accepted);
                }
                let parsed: ServerJsonRpcMessage = serde_json::from_slice(&body)?;
                Ok(StreamableHttpPostResponse::Json(parsed, answer.session))
            }
            // A notification or response needs no answer, and some servers
            // send an empty 200 for one.
            _ if only_acknowledged => Ok(StreamableHttpPostResponse::Accepted),
            other => Err(StreamableHttpError::UnexpectedContentType(
                other.map(str::to_owned),
            )),
        }
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), StreamableHttpError<Self::Error>> {
        let answer = self
            .send(
                Method::Delete,
                &uri,
                Some(&session_id),
                custom_headers,
                None,
            )
            .await?;
        match answer.status {
            // A server may not let clients end sessions.
            405 => Ok(()),
            status if (200..300).contains(&status) => Ok(()),
            status => Err(refused(status, true)),
        }
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        mut custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        let is_standing_open = last_event_id.is_none();
        // No `Accept` here: the carrier owns the media types (the vault
        // broker sets `text/event-stream` for a GET and refuses the header
        // as an extra), so every exchange stays valid through the broker.
        if let Some(last_event_id) = last_event_id {
            validate_event_id(&last_event_id).map_err(|_| {
                StreamableHttpError::UnexpectedServerResponse(Cow::Borrowed(
                    "the server's event ID is not a valid header value",
                ))
            })?;
            let value = HeaderValue::from_str(&last_event_id).map_err(|_| {
                StreamableHttpError::UnexpectedServerResponse(Cow::Borrowed(
                    "the server's event ID is not a valid header value",
                ))
            })?;
            custom_headers.insert(HeaderName::from_static("last-event-id"), value);
        }
        let answer = self
            .send(
                Method::Get,
                &uri,
                session_id.as_deref(),
                custom_headers,
                None,
            )
            .await?;
        match (answer.status, answer.content_type.as_deref()) {
            (405, _) => Err(StreamableHttpError::ServerDoesNotSupportSse),
            (status, _) if !(200..300).contains(&status) => {
                Err(refused(status, session_id.is_some()))
            }
            (_, Some(EVENT_STREAM)) => Ok(events(answer.body, self.max_sse_event_bytes)),
            // Minimal servers that answer an empty 200 to the standing GET
            // without text/event-stream simply do not offer a standing stream.
            (_, None) if is_standing_open => Err(StreamableHttpError::ServerDoesNotSupportSse),
            (_, other) => Err(StreamableHttpError::UnexpectedContentType(
                other.map(str::to_owned),
            )),
        }
    }
}

/// Start a session with the server at `url`, sending every exchange
/// through `carrier`. Stopping or dropping the session ends it at the
/// server too.
pub async fn connect<C: Carrier>(
    carrier: Arc<C>,
    url: &str,
    limits: crate::Limits,
) -> Result<crate::Session, crate::McpError> {
    connect_with_hooks(carrier, url, limits, crate::SessionHooks::default()).await
}

/// Like [`connect`], attaching optional policy-gated sampling and user-bridged
/// elicitation hooks (`INT-033`).
pub async fn connect_with_hooks<C: Carrier>(
    carrier: Arc<C>,
    url: &str,
    limits: crate::Limits,
    hooks: crate::SessionHooks,
) -> Result<crate::Session, crate::McpError> {
    use rmcp::transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    };
    let mut config = StreamableHttpClientTransportConfig::with_uri(url.to_owned());
    config.max_sse_event_size = limits.max_sse_event_bytes;
    // Standing GET SSE streams reconnect up to a bounded cap with Last-Event-ID;
    // POST response streams strip event IDs in `HttpClient::resuming` so rmcp
    // never double-retries them.
    config.retry_config = Arc::new(BoundedStandingRetry::default());
    let stop = CancellationToken::new();
    // A start that fails, or is abandoned, ends its open exchanges too.
    let guard = stop.clone().drop_guard();
    let session = crate::Session::start_with_hooks(
        StreamableHttpClientTransport::with_client(
            HttpClient::with_max_sse_event_bytes(carrier, stop, limits.max_sse_event_bytes),
            config,
        ),
        None,
        limits,
        hooks,
    )
    .await?;
    guard.disarm();
    Ok(session)
}

#[cfg(test)]
mod tests;
