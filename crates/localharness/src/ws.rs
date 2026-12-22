//! Loopback-only WebSocket `protojson` transport (`agent206 localharness --ws-loopback`, `INT-019`).
//!
//! Security boundaries:
//! - Refuses any non-loopback bind address (`127.0.0.1` or `[::1]` only).
//! - Refuses sealed environments (`ENV-007`).
//! - Authenticates every HTTP upgrade with a per-session 256-bit random bearer
//!   token verified in constant time via `subtle::ConstantTimeEq`.
//! - Never puts the token in the WebSocket URL or tracing logs.
//! - Enforces bounded WebSocket frame and message sizes (`MAX_FRAME_BYTES`).
//! - Cancels any active gateway turns cleanly on disconnect or `Shutdown`.
use crate::bridge::{BridgeConfig, HarnessBackend, SessionBridge};
use crate::proto::{
    DecodedRequest, StructuredError, WireResponse, WireServerMessage, WsStartupHandshake,
    decode_request,
};
use crate::{
    LocalHarnessError, PROTOCOL_VERSION, SessionToken, ensure_unsealed, validate_loopback,
};
use a206_core::Ignore;
use futures_util::{SinkExt, StreamExt};
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::{
    self, Message,
    handshake::server::{ErrorResponse, Request, Response},
    http::{StatusCode, header::AUTHORIZATION},
    protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode},
};

/// Custom header alternative to `Authorization: Bearer <token>`.
pub const TOKEN_HEADER: &str = "x-localharness-token";

/// A bound, authenticated loopback WebSocket server ready to accept clients.
pub struct BoundWsServer<B: HarnessBackend> {
    listener: TcpListener,
    local_addr: SocketAddr,
    token: SessionToken,
    backend: B,
    config: BridgeConfig,
}

impl<B: HarnessBackend> BoundWsServer<B> {
    /// Validate security boundaries (`ENV-007` and loopback-only), generate a
    /// fresh per-session random token, and bind the TCP listener.
    pub async fn bind(
        root: &Path,
        addr: SocketAddr,
        backend: B,
        config: BridgeConfig,
    ) -> Result<Self, LocalHarnessError> {
        ensure_unsealed(root)?;
        validate_loopback(addr)?;
        let token = SessionToken::generate()?;
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|source| LocalHarnessError::Bind { addr, source })?;
        let local_addr = listener
            .local_addr()
            .map_err(|source| LocalHarnessError::Bind { addr, source })?;
        // Re-verify the resolved address is loopback (defense in depth).
        validate_loopback(local_addr)?;
        Ok(Self {
            listener,
            local_addr,
            token,
            backend,
            config,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Build the one-time startup handshake payload emitted on stdout.
    pub fn handshake(&self) -> WsStartupHandshake {
        WsStartupHandshake {
            ready: true,
            url: format!("ws://{}", self.local_addr),
            protocol_version: PROTOCOL_VERSION,
            auth_header: "Authorization".to_owned(),
            auth_scheme: "Bearer".to_owned(),
            token: self.token.as_str().to_owned(),
        }
    }

    /// Serve connections until an authenticated client sends `Shutdown` or
    /// `shutdown_signal` resolves.
    pub async fn serve_until(
        self,
        shutdown_signal: impl Future<Output = ()>,
    ) -> Result<(), LocalHarnessError> {
        let stop = Arc::new(Notify::new());
        let mut connections = tokio::task::JoinSet::new();
        tokio::pin!(shutdown_signal);

        tracing::info!(addr = %self.local_addr, "localharness loopback WebSocket listening");

        loop {
            tokio::select! {
                () = &mut shutdown_signal => break,
                () = stop.notified() => break,
                accepted = self.listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(pair) => pair,
                        Err(error) => {
                            tracing::warn!(
                                error = &error as &dyn std::error::Error,
                                "failed to accept loopback WebSocket TCP connection"
                            );
                            continue;
                        }
                    };
                    if !peer.ip().is_loopback() {
                        tracing::warn!(%peer, "refused non-loopback peer connection");
                        continue;
                    }
                    let token = self.token.clone();
                    let backend = self.backend.clone();
                    let config = self.config;
                    let stop = stop.clone();
                    connections.spawn(async move {
                        if let Err(error) = handle_connection(stream, token, backend, config, stop).await {
                            tracing::debug!(
                                error = &error as &dyn std::error::Error,
                                "localharness WebSocket connection ended with error"
                            );
                        }
                    });
                }
            }
        }

        while let Some(joined) = connections.join_next().await {
            if let Err(error) = joined {
                tracing::debug!(
                    error = &error as &dyn std::error::Error,
                    "localharness WebSocket task join error"
                );
            }
        }
        Ok(())
    }

    /// Serve connections until an authenticated client sends `Shutdown`.
    pub async fn serve(self) -> Result<(), LocalHarnessError> {
        self.serve_until(std::future::pending::<()>()).await
    }
}

// The handshake callback's `ErrorResponse` type is fixed by tungstenite.
#[allow(clippy::result_large_err)]
async fn handle_connection<B: HarnessBackend>(
    stream: TcpStream,
    token: SessionToken,
    backend: B,
    config: BridgeConfig,
    server_stop: Arc<Notify>,
) -> Result<(), LocalHarnessError> {
    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(config.max_frame_bytes);
    ws_config.max_frame_size = Some(config.max_frame_bytes);

    let ws_stream = tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        move |req: &Request, response: Response| authorize_upgrade(req, response, &token),
        Some(ws_config),
    )
    .await
    .map_err(|err| LocalHarnessError::WebSocket(Box::new(err)))?;

    let (mut sink, mut source) = ws_stream.split();
    let (event_tx, mut event_rx) = mpsc::channel::<WireServerMessage>(64);
    let mut bridge = SessionBridge::new(backend, config, event_tx);
    let max_frame_bytes = config.max_frame_bytes;

    loop {
        tokio::select! {
            outbound = event_rx.recv() => {
                let Some(message) = outbound else {
                    break;
                };
                if send_ws_message(&mut sink, &message, max_frame_bytes).await.is_err() {
                    break;
                }
            }
            incoming = source.next() => {
                let Some(frame_result) = incoming else {
                    break;
                };
                let frame = match frame_result {
                    Ok(frame) => frame,
                    Err(tungstenite::Error::Capacity(_)) => {
                        let response = WireServerMessage::Response(WireResponse::err(
                            String::new(),
                            StructuredError::new(
                                "frame_too_large",
                                format!("WebSocket message exceeded the {max_frame_bytes}-byte limit"),
                            ),
                        ));
                        // Peer may already be closing after sending an oversized message.
                        send_ws_message(&mut sink, &response, max_frame_bytes).await.ignore();
                        sink.send(Message::Close(Some(CloseFrame {
                            code: CloseCode::Size,
                            reason: "frame exceeds maximum size".into(),
                        })))
                        .await
                        .ignore();
                        break;
                    }
                    Err(_) => break,
                };

                match frame {
                    Message::Text(text) => {
                        if text.len() > max_frame_bytes {
                            let response = WireServerMessage::Response(WireResponse::err(
                                String::new(),
                                StructuredError::new(
                                    "frame_too_large",
                                    format!(
                                        "message payload of {} bytes exceeds the {max_frame_bytes}-byte limit",
                                        text.len()
                                    ),
                                ),
                            ));
                            send_ws_message(&mut sink, &response, max_frame_bytes)
                                .await
                                .ignore();
                            sink.send(Message::Close(Some(CloseFrame {
                                code: CloseCode::Size,
                                reason: "frame exceeds maximum size".into(),
                            })))
                            .await
                            .ignore();
                            break;
                        }
                        let response = match decode_request(text.as_bytes()) {
                            Ok(DecodedRequest::Ok(req)) => bridge.handle_request(req).await,
                            Ok(DecodedRequest::Invalid { id, error }) => {
                                WireResponse::err(id, error)
                            }
                            Err(LocalHarnessError::MalformedFrame(err)) => WireResponse::err(
                                String::new(),
                                StructuredError::new("malformed_frame", err.to_string()),
                            ),
                            Err(error) => WireResponse::err(
                                String::new(),
                                StructuredError::new("protocol", error.to_string()),
                            ),
                        };
                        let msg = WireServerMessage::Response(response);
                        if send_ws_message(&mut sink, &msg, max_frame_bytes).await.is_err() {
                            break;
                        }
                        if bridge.shutdown_requested() {
                            server_stop.notify_waiters();
                            break;
                        }
                    }
                    Message::Ping(payload) => {
                        if sink.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Message::Pong(_) => {}
                    Message::Binary(_) => {
                        let response = WireServerMessage::Response(WireResponse::err(
                            String::new(),
                            StructuredError::new(
                                "invalid_request",
                                "localharness WebSocket transport requires UTF-8 protojson text frames",
                            ),
                        ));
                        if send_ws_message(&mut sink, &response, max_frame_bytes)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    Message::Frame(_) => {}
                }
            }
        }
    }

    bridge.shutdown().await;
    while let Ok(message) = event_rx.try_recv() {
        if send_ws_message(&mut sink, &message, max_frame_bytes)
            .await
            .is_err()
        {
            break;
        }
    }
    // Closing an already-closed peer socket is unactionable during teardown.
    sink.close().await.ignore();
    Ok(())
}

// `ErrorResponse` is tungstenite's handshake-callback error type.
#[allow(clippy::result_large_err)]
fn authorize_upgrade(
    req: &Request,
    response: Response,
    token: &SessionToken,
) -> Result<Response, ErrorResponse> {
    if extract_presented_token(req).is_some_and(|presented| token.verify(presented)) {
        Ok(response)
    } else {
        tracing::warn!("rejected unauthorized localharness WebSocket upgrade");
        let rejected = tungstenite::http::Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header("WWW-Authenticate", "Bearer realm=\"agent206-localharness\"")
            .body(Some("unauthorized".to_owned()))
            .unwrap_or_else(|_| {
                let mut fallback =
                    tungstenite::http::Response::new(Some("unauthorized".to_owned()));
                *fallback.status_mut() = StatusCode::UNAUTHORIZED;
                fallback
            });
        Err(rejected)
    }
}

fn extract_presented_token(req: &Request) -> Option<&str> {
    if let Some(auth) = req.headers().get(AUTHORIZATION)
        && let Ok(value) = auth.to_str()
        && let Some((scheme, candidate)) = value.split_once(' ')
        && scheme.eq_ignore_ascii_case("bearer")
    {
        return Some(candidate.trim());
    }
    if let Some(custom) = req.headers().get(TOKEN_HEADER)
        && let Ok(value) = custom.to_str()
    {
        return Some(value.trim());
    }
    None
}

async fn send_ws_message<S>(
    sink: &mut S,
    message: &WireServerMessage,
    max_frame_bytes: usize,
) -> Result<(), LocalHarnessError>
where
    S: futures_util::Sink<Message, Error = tungstenite::Error> + Unpin,
{
    let encoded = serde_json::to_string(message).map_err(LocalHarnessError::MalformedFrame)?;
    if encoded.len() > max_frame_bytes {
        return Err(LocalHarnessError::FrameTooLarge {
            size: encoded.len(),
            max: max_frame_bytes,
        });
    }
    sink.send(Message::Text(encoded.into()))
        .await
        .map_err(|err| LocalHarnessError::WebSocket(Box::new(err)))
}
