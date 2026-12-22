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
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio_tungstenite::tungstenite::{
    self, Message,
    handshake::server::{ErrorResponse, Request, Response},
    http::{StatusCode, header::AUTHORIZATION},
    protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode},
};

/// Custom header alternative to `Authorization: Bearer <token>`.
pub const TOKEN_HEADER: &str = "x-localharness-token";

/// Maximum socket I/O time spent draining final turn events and sending a
/// WebSocket `Close` frame on an orderly shutdown before abandoning the socket.
const SHUTDOWN_CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

/// Bounds on connections that have not (yet) proven they hold the session token.
///
/// A local process can open sockets without ever presenting a token. Capping and
/// timing out the unauthenticated phase keeps such sockets from using up the
/// capacity SDK clients need; authenticated connections are not counted here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WsLimits {
    /// Longest a socket may take to complete the authenticated upgrade.
    pub handshake_timeout: Duration,
    /// Most sockets allowed in the upgrade phase at once; further ones are closed.
    pub max_pending_handshakes: usize,
    /// Longest to wait for connection handlers to finish after shutdown begins
    /// before the remaining ones are aborted.
    pub drain_timeout: Duration,
}

impl Default for WsLimits {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(5),
            max_pending_handshakes: 8,
            drain_timeout: Duration::from_secs(10),
        }
    }
}

/// A bound, authenticated loopback WebSocket server ready to accept clients.
pub struct BoundWsServer<B: HarnessBackend> {
    listener: TcpListener,
    local_addr: SocketAddr,
    token: SessionToken,
    backend: B,
    config: BridgeConfig,
    limits: WsLimits,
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
            limits: WsLimits::default(),
        })
    }

    /// Replace the default bounds on unauthenticated connections and shutdown draining.
    #[must_use]
    pub fn with_limits(mut self, limits: WsLimits) -> Self {
        self.limits = limits;
        self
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
    ///
    /// Either one raises a persistent stop signal that the accept loop and every
    /// connection handler observe: the listener stops accepting, each handler
    /// cancels its own turns and closes its socket, and the drain is bounded by
    /// [`WsLimits::drain_timeout`].
    pub async fn serve_until(
        self,
        shutdown_signal: impl Future<Output = ()>,
    ) -> Result<(), LocalHarnessError> {
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let stop_tx = Arc::new(stop_tx);
        let pending_handshakes = Arc::new(Semaphore::new(self.limits.max_pending_handshakes));
        let mut connections = tokio::task::JoinSet::new();
        tokio::pin!(shutdown_signal);

        tracing::info!(addr = %self.local_addr, "localharness loopback WebSocket listening");

        loop {
            tokio::select! {
                () = &mut shutdown_signal => break,
                _ = stopped(&mut stop_rx) => break,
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
                    let Ok(handshake_slot) = pending_handshakes.clone().try_acquire_owned() else {
                        tracing::warn!(%peer, "refused connection: too many pending WebSocket handshakes");
                        continue;
                    };
                    let connection = Connection {
                        token: self.token.clone(),
                        backend: self.backend.clone(),
                        config: self.config.clone(),
                        handshake_timeout: self.limits.handshake_timeout,
                        stop_tx: stop_tx.clone(),
                        stop_rx: stop_tx.subscribe(),
                    };
                    connections.spawn(async move {
                        if let Err(error) = handle_connection(stream, connection, handshake_slot).await {
                            tracing::debug!(
                                error = &error as &dyn std::error::Error,
                                "localharness WebSocket connection ended with error"
                            );
                        }
                    });
                }
            }
        }

        // Handlers started later and the ones already running both see this.
        stop_tx.send_replace(true);
        drop(self.listener);
        let drained = tokio::time::timeout(self.limits.drain_timeout, async {
            while let Some(joined) = connections.join_next().await {
                if let Err(error) = joined {
                    tracing::debug!(
                        error = &error as &dyn std::error::Error,
                        "localharness WebSocket task join error"
                    );
                }
            }
        })
        .await;
        if drained.is_err() {
            tracing::warn!(
                remaining = connections.len(),
                "localharness WebSocket connections did not drain in time; aborting them"
            );
            connections.abort_all();
            // Aborted tasks report cancellation, which is the requested outcome.
            while connections.join_next().await.is_some() {}
        }
        Ok(())
    }

    /// Serve connections until an authenticated client sends `Shutdown`.
    pub async fn serve(self) -> Result<(), LocalHarnessError> {
        self.serve_until(std::future::pending::<()>()).await
    }
}

/// Resolve once the server's stop signal is raised, immediately if it already was.
///
/// Cancel-safe. The sender lives as long as any handler or the accept loop, so a
/// closed channel cannot happen; it is treated as a stop too.
async fn stopped(signal: &mut watch::Receiver<bool>) {
    // A `Ref` guard must not live across an await, so only its outcome is kept.
    signal.wait_for(|raised| *raised).await.map(|_| ()).ignore();
}

/// Everything one accepted socket needs to run its session.
struct Connection<B: HarnessBackend> {
    token: SessionToken,
    backend: B,
    config: BridgeConfig,
    handshake_timeout: Duration,
    /// Raised by this connection's `Shutdown`; observed by every connection.
    stop_tx: Arc<watch::Sender<bool>>,
    stop_rx: watch::Receiver<bool>,
}

// The handshake callback's `ErrorResponse` type is fixed by tungstenite.
#[allow(clippy::result_large_err)]
async fn handle_connection<B: HarnessBackend>(
    stream: TcpStream,
    connection: Connection<B>,
    handshake_slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<(), LocalHarnessError> {
    let Connection {
        token,
        backend,
        config,
        handshake_timeout,
        stop_tx,
        mut stop_rx,
    } = connection;
    let mut ws_config = WebSocketConfig::default();
    ws_config.max_message_size = Some(config.max_frame_bytes);
    ws_config.max_frame_size = Some(config.max_frame_bytes);

    let upgrade = tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        move |req: &Request, response: Response| authorize_upgrade(req, response, &token),
        Some(ws_config),
    );
    let ws_stream = tokio::select! {
        upgraded = tokio::time::timeout(handshake_timeout, upgrade) => match upgraded {
            Ok(Ok(ws_stream)) => ws_stream,
            Ok(Err(err)) => return Err(LocalHarnessError::WebSocket(Box::new(err))),
            Err(_) => return Err(LocalHarnessError::HandshakeTimeout(handshake_timeout)),
        },
        _ = stopped(&mut stop_rx) => return Ok(()),
    };
    // Authenticated: this socket no longer counts against the pending-handshake cap.
    drop(handshake_slot);

    let (mut sink, mut source) = ws_stream.split();
    let (event_tx, mut event_rx) = mpsc::channel::<WireServerMessage>(64);
    let max_frame_bytes = config.max_frame_bytes;
    let mut bridge = SessionBridge::new(backend, config, event_tx);

    let mut write_aborted = false;
    loop {
        tokio::select! {
            biased;
            // Server shutdown: leave the loop, then drain final events and
            // send a Close frame within the bounded grace window.
            () = stopped(&mut stop_rx) => break,
            outbound = event_rx.recv() => {
                let Some(message) = outbound else {
                    break;
                };
                match or_stop(
                    send_ws_message(&mut sink, &message, max_frame_bytes),
                    &mut stop_rx,
                )
                .await
                {
                    Some(Ok(())) => {}
                    Some(Err(_)) | None => {
                        write_aborted = true;
                        break;
                    }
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
                        if let Some(result) = or_stop(
                            send_ws_message(&mut sink, &response, max_frame_bytes),
                            &mut stop_rx,
                        )
                        .await
                        {
                            result.ignore();
                        }
                        if let Some(result) = or_stop(
                            sink.send(Message::Close(Some(CloseFrame {
                                code: CloseCode::Size,
                                reason: "frame exceeds maximum size".into(),
                            }))),
                            &mut stop_rx,
                        )
                        .await
                        {
                            result.ignore();
                        }
                        // Close(Size) was already attempted above; skip orderly teardown.
                        write_aborted = true;
                        break;
                    }
                    Err(_) => {
                        write_aborted = true;
                        break;
                    }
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
                            if let Some(result) = or_stop(
                                send_ws_message(&mut sink, &response, max_frame_bytes),
                                &mut stop_rx,
                            )
                            .await
                            {
                                result.ignore();
                            }
                            if let Some(result) = or_stop(
                                sink.send(Message::Close(Some(CloseFrame {
                                    code: CloseCode::Size,
                                    reason: "frame exceeds maximum size".into(),
                                }))),
                                &mut stop_rx,
                            )
                            .await
                            {
                                result.ignore();
                            }
                            // Close(Size) was already attempted above; skip orderly teardown.
                            write_aborted = true;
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
                        match or_stop(
                            send_ws_message(&mut sink, &msg, max_frame_bytes),
                            &mut stop_rx,
                        )
                        .await
                        {
                            Some(Ok(())) => {}
                            Some(Err(_)) | None => {
                                write_aborted = true;
                                break;
                            }
                        }
                        if bridge.shutdown_requested() {
                            stop_tx.send_replace(true);
                            break;
                        }
                    }
                    Message::Ping(payload) => {
                        match or_stop(sink.send(Message::Pong(payload)), &mut stop_rx).await {
                            Some(Ok(())) => {}
                            Some(Err(_)) | None => {
                                write_aborted = true;
                                break;
                            }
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
                        match or_stop(
                            send_ws_message(&mut sink, &response, max_frame_bytes),
                            &mut stop_rx,
                        )
                        .await
                        {
                            Some(Ok(())) => {}
                            Some(Err(_)) | None => {
                                write_aborted = true;
                                break;
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Frame(_) => {}
                }
            }
        }
    }

    if write_aborted {
        // Release the receiver before shutting down so any turn task blocked
        // in `event_tx.send` unblocks immediately without touching the socket.
        drop(event_rx);
        bridge.shutdown().await;
        // Dropping `sink` closes the TCP connection without risking a block on
        // a full send buffer.
        return Ok(());
    }

    // Orderly shutdown on a writable connection: drain turn events concurrently
    // with `bridge.shutdown()` so `event_tx` cannot fill up and stall turn
    // completion, then send a WebSocket Close frame within a bounded budget.
    let mut socket_budget = SHUTDOWN_CLOSE_TIMEOUT;
    let mut event_rx = Some(event_rx);
    let mut socket_open = true;
    {
        let shutdown = bridge.shutdown();
        tokio::pin!(shutdown);
        let mut shutdown_done = false;
        while !shutdown_done {
            if !socket_open {
                // Socket failed or timed out during grace window: release the
                // receiver so any blocked `event_tx.send` finishes immediately.
                event_rx.take();
                shutdown.await;
                return Ok(());
            }
            let Some(rx) = event_rx.as_mut() else {
                shutdown.await;
                return Ok(());
            };
            tokio::select! {
                biased;
                () = &mut shutdown => shutdown_done = true,
                maybe_event = rx.recv() => match maybe_event {
                    Some(message) => {
                        match send_within_budget(
                            send_ws_message(&mut sink, &message, max_frame_bytes),
                            &mut socket_budget,
                        )
                        .await
                        {
                            Some(Ok(())) => {}
                            Some(Err(_)) | None => socket_open = false,
                        }
                    }
                    None => {
                        event_rx.take();
                        shutdown.await;
                        return Ok(());
                    }
                },
            }
        }
    }

    if let Some(mut rx) = event_rx {
        while let Ok(message) = rx.try_recv() {
            match send_within_budget(
                send_ws_message(&mut sink, &message, max_frame_bytes),
                &mut socket_budget,
            )
            .await
            {
                Some(Ok(())) => {}
                Some(Err(_)) | None => return Ok(()),
            }
        }
    }
    // Closing an already-closed peer socket is unactionable during teardown.
    if let Some(result) = send_within_budget(sink.close(), &mut socket_budget).await {
        result.ignore();
    }
    Ok(())
}

/// Run a socket write future within the remaining shutdown grace `budget`.
///
/// Returns `None` once the budget is exhausted; elapsed time is deducted so
/// the total socket wait across event draining and closing stays bounded.
async fn send_within_budget<F: Future>(future: F, budget: &mut Duration) -> Option<F::Output> {
    if budget.is_zero() {
        return None;
    }
    let started = tokio::time::Instant::now();
    let result = tokio::time::timeout(*budget, future).await.ok();
    *budget = budget.saturating_sub(started.elapsed());
    result
}

/// Race a future against the server stop signal, returning `None` if stop fired.
///
/// The stop branch is polled first so a stalled socket write never keeps a
/// connection handler from entering `SessionBridge::shutdown`.
async fn or_stop<F: Future>(future: F, stop_rx: &mut watch::Receiver<bool>) -> Option<F::Output> {
    tokio::select! {
        biased;
        () = stopped(stop_rx) => None,
        output = future => Some(output),
    }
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
