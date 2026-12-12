//! MCP's Streamable HTTP transport over a carrier the gateway supplies. The
//! client never makes a connection itself: each exchange is handed to a
//! [`Carrier`], which in Agent 206 is the vault broker, so a server's
//! credential is attached there and never reaches this process (INT-031).
pub use bytes::Bytes;
use futures_util::{StreamExt, future::BoxFuture, stream::BoxStream};
use http::{HeaderName, HeaderValue};
use rmcp::{
    model::{ClientJsonRpcMessage, ServerJsonRpcMessage},
    transport::streamable_http_client::{
        StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
    },
};
use sse_stream::{Error as SseError, Sse, SseStream};
use std::{borrow::Cow, collections::HashMap, sync::Arc};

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
/// The server's standing event stream (a `GET` without `Last-Event-ID`) is
/// not opened: it would hold a carrier connection for the whole session,
/// and server-initiated requests are not supported. Responses to posts are
/// streamed, and a broken one is resumed.
pub struct HttpClient<C> {
    carrier: Arc<C>,
}

impl<C> Clone for HttpClient<C> {
    fn clone(&self) -> Self {
        Self {
            carrier: self.carrier.clone(),
        }
    }
}

impl<C: Carrier> HttpClient<C> {
    pub fn new(carrier: Arc<C>) -> Self {
        Self { carrier }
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
        self.carrier
            .send(Exchange {
                method,
                url: uri.to_owned(),
                session: session.map(str::to_owned),
                headers,
                body,
            })
            .await
            .map_err(StreamableHttpError::Client)
    }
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
) -> BoxStream<'static, Result<Sse, SseError>> {
    SseStream::from_bytes_stream(body).boxed()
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
                custom_headers,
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
            Some(EVENT_STREAM) => Ok(StreamableHttpPostResponse::Sse(
                events(answer.body),
                answer.session,
            )),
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
        let Some(last_event_id) = last_event_id else {
            return Err(StreamableHttpError::ServerDoesNotSupportSse);
        };
        let value = HeaderValue::from_str(&last_event_id).map_err(|_| {
            StreamableHttpError::UnexpectedServerResponse(Cow::Borrowed(
                "the server's event ID is not a valid header value",
            ))
        })?;
        custom_headers.insert(HeaderName::from_static("last-event-id"), value);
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
            (_, Some(EVENT_STREAM)) => Ok(events(answer.body)),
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
    use rmcp::transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    };
    let config = StreamableHttpClientTransportConfig::with_uri(url.to_owned());
    crate::Session::start(
        StreamableHttpClientTransport::with_client(HttpClient::new(carrier), config),
        None,
        limits,
    )
    .await
}

#[cfg(test)]
mod tests;
