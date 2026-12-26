//! Dedicated gateway I/O worker. Reconnect unsent work; never repeat an accepted mutation.
use a206_core::{Command, ErrorKind, Event, Ignore, Reply};
use a206_protocol::{Request, Response};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};
use tokio::sync::{Mutex, mpsc, oneshot};

/// Server-pushed event stream returned by [`Client::subscribe`] (GW-008).
/// Dropping it automatically unsubscribes on the gateway connection so
/// abandoned streams never exhaust per-connection subscription slots.
#[derive(Debug)]
pub struct PushReceiver {
    subscription: uuid::Uuid,
    receiver: mpsc::Receiver<PushEvent>,
    unsubscribe: Option<mpsc::UnboundedSender<uuid::Uuid>>,
}

impl PushReceiver {
    pub async fn recv(&mut self) -> Option<PushEvent> {
        self.receiver.recv().await
    }

    pub fn try_recv(&mut self) -> std::result::Result<PushEvent, mpsc::error::TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn close(&mut self) {
        self.receiver.close();
        if let Some(unsub) = self.unsubscribe.take() {
            unsub.send(self.subscription).ignore();
        }
    }
}

impl Drop for PushReceiver {
    fn drop(&mut self) {
        if let Some(unsub) = self.unsubscribe.take() {
            unsub.send(self.subscription).ignore();
        }
    }
}

/// A server-pushed item delivered to an active [`Client::subscribe`] stream
/// (GW-008).
#[derive(Debug, Clone, PartialEq)]
pub enum PushEvent {
    Event(Box<Event>),
    /// The server dropped live events because this subscriber lagged behind;
    /// fetch a fresh snapshot and resubscribe from `last_event`.
    ResyncRequired {
        last_event: u64,
    },
}

/// Result of [`Client::subscribe`] (GW-008).
#[derive(Debug)]
pub enum ClientSubscription {
    Subscribed {
        subscription: uuid::Uuid,
        last_event: u64,
        replay: Vec<Event>,
        events: PushReceiver,
    },
    ResyncRequired {
        last_event: u64,
        earliest_available: u64,
    },
}
/// Why a gateway call did not produce a reply. A command the gateway ran and
/// rejected is `Ok(Reply::Error(..))`, not one of these.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("gateway disconnected")]
    Disconnected,
    #[error("gateway reply lost; refresh before repeating an action")]
    ReplyLost,
    #[error("could not start the gateway connection runtime")]
    Runtime(#[source] std::io::Error),
    #[error(transparent)]
    Launch(#[from] crate::transport::LaunchError),
    #[error("could not launch the gateway connection")]
    Spawn(#[source] std::io::Error),
    #[error("gateway {0} pipe missing")]
    Pipe(&'static str),
    #[error("gateway has too many outstanding requests")]
    Busy,
    #[error("request id is already in flight")]
    InFlight,
    #[error("gateway returned an unexpected reply to subscribe")]
    UnexpectedReply,
    #[error(transparent)]
    Rejected(a206_core::ErrorReport),
    #[error(
        "gateway connection was lost; the command may have completed; refresh state before retrying"
    )]
    Lost {
        /// The gateway's last diagnostics, kept as a cause rather than message text.
        #[source]
        diagnostics: Option<Diagnostics>,
    },
}
impl crate::error::Classified for ClientError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Disconnected
            | Self::ReplyLost
            | Self::Spawn(_)
            | Self::Busy
            | Self::Lost { .. } => ErrorKind::Unavailable,
            Self::InFlight => ErrorKind::Conflict,
            Self::UnexpectedReply => ErrorKind::Protocol,
            Self::Rejected(report) => return Some(report.kind).filter(|k| *k != ErrorKind::Other),
            Self::Runtime(_) | Self::Pipe(_) => ErrorKind::Internal,
            // `transparent` hides the launch error from the chain.
            Self::Launch(error) => return crate::error::classify(error),
        })
    }
}
/// The tail of the gateway's standard error, shown as received.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Diagnostics(pub String);
type Result<T, E = ClientError> = std::result::Result<T, E>;
struct Call {
    request: Request<Command>,
    reply: oneshot::Sender<Result<Reply>>,
    /// When set, registers a server-push sink under `request.id` before the
    /// `Subscribe` frame is written, preventing any race with live pushes.
    push: Option<mpsc::Sender<PushEvent>>,
}
type Pending = Arc<Mutex<HashMap<uuid::Uuid, oneshot::Sender<Result<Reply>>>>>;
type Subscriptions = Arc<Mutex<HashMap<uuid::Uuid, mpsc::Sender<PushEvent>>>>;
type WireSubscriptions = Arc<Mutex<HashSet<uuid::Uuid>>>;
#[derive(Clone)]
pub struct Client {
    sender: mpsc::Sender<Call>,
    unsubscribe: mpsc::UnboundedSender<uuid::Uuid>,
}
impl Client {
    pub fn start(root: PathBuf, remote: Option<String>) -> Self {
        Self::connect(root, remote, true, false)
    }
    pub fn attach(root: PathBuf, remote: Option<String>) -> Self {
        Self::connect(root, remote, false, false)
    }
    pub fn launch(root: PathBuf, remote: Option<String>) -> Self {
        Self::connect(root, remote, true, true)
    }
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
    fn connect(root: PathBuf, remote: Option<String>, start: bool, explicit: bool) -> Self {
        let (sender, receiver) = mpsc::channel(32);
        let (unsubscribe, unsub_rx) = mpsc::unbounded_channel();
        let unsub_worker = unsubscribe.clone();
        std::thread::spawn(move || {
            let result = tokio::runtime::Runtime::new()
                .map_err(ClientError::Runtime)
                .and_then(|runtime| {
                    runtime.block_on(run(
                        root,
                        remote,
                        receiver,
                        unsub_worker,
                        unsub_rx,
                        start,
                        explicit,
                    ))
                });
            if let Err(error) = result {
                crate::error::handle("gateway_connection", &error);
            }
        });
        Self {
            sender,
            unsubscribe,
        }
    }
    pub async fn call(&self, body: Command) -> Result<Reply> {
        self.call_with_id(uuid::Uuid::new_v4(), body).await
    }
    pub async fn call_with_id(&self, id: uuid::Uuid, body: Command) -> Result<Reply> {
        let (sender, receiver) = oneshot::channel();
        self.sender
            .send(Call {
                request: Request { id, body },
                reply: sender,
                push: None,
            })
            .await
            .map_err(|_| ClientError::Disconnected)?;
        receiver.await.map_err(|_| ClientError::ReplyLost)?
    }

    /// Subscribe to server-pushed gateway events starting after cursor `since`
    /// without disrupting concurrent request/response calls (GW-008).
    pub async fn subscribe(&self, since: u64) -> Result<ClientSubscription> {
        let id = uuid::Uuid::new_v4();
        let (reply_tx, reply_rx) = oneshot::channel();
        let (push_tx, push_rx) = mpsc::channel(256);
        self.sender
            .send(Call {
                request: Request {
                    id,
                    body: Command::Subscribe { since },
                },
                reply: reply_tx,
                push: Some(push_tx),
            })
            .await
            .map_err(|_| ClientError::Disconnected)?;
        let reply = reply_rx.await.map_err(|_| ClientError::ReplyLost)??;
        match reply {
            Reply::Subscribed {
                subscription,
                last_event,
                replay,
            } => Ok(ClientSubscription::Subscribed {
                subscription,
                last_event,
                replay,
                events: PushReceiver {
                    subscription,
                    receiver: push_rx,
                    unsubscribe: Some(self.unsubscribe.clone()),
                },
            }),
            Reply::ResyncRequired {
                last_event,
                earliest_available,
            } => Ok(ClientSubscription::ResyncRequired {
                last_event,
                earliest_available,
            }),
            Reply::Error(report) => Err(ClientError::Rejected(report)),
            _ => Err(ClientError::UnexpectedReply),
        }
    }

    /// Stop an active server-push event subscription (GW-008).
    pub async fn unsubscribe(&self, subscription: uuid::Uuid) -> Result<()> {
        match self.call(Command::Unsubscribe { subscription }).await? {
            Reply::Ok => Ok(()),
            Reply::Error(report) => Err(ClientError::Rejected(report)),
            _ => Err(ClientError::UnexpectedReply),
        }
    }
}
async fn run(
    root: PathBuf,
    remote: Option<String>,
    mut receiver: mpsc::Receiver<Call>,
    unsub_tx: mpsc::UnboundedSender<uuid::Uuid>,
    mut unsub_rx: mpsc::UnboundedReceiver<uuid::Uuid>,
    mut start: bool,
    mut explicit: bool,
) -> Result<()> {
    while let Some(first) = receiver.recv().await {
        // Drop stale unsubscribe requests from a prior disconnected session.
        while unsub_rx.try_recv().is_ok() {}
        let attach_only_local = remote.is_none() && !start;
        let child = crate::transport::gateway_command(&root, remote.as_deref(), start, explicit)
            .map_err(ClientError::Launch)
            .and_then(|mut command| command.spawn().map_err(ClientError::Spawn));
        // Only initial connection or an explicit user Start may launch a service.
        start = false;
        explicit = false;
        match child {
            Ok(child) => {
                let stopped =
                    connection(child, first, &mut receiver, &unsub_tx, &mut unsub_rx).await?;
                // An explicit stop remains stopped until the user reconnects the client.
                if stopped {
                    return Ok(());
                }
            }
            #[cfg(unix)]
            Err(ClientError::Launch(crate::transport::LaunchError::ExecutableReplaced))
                if attach_only_local =>
            {
                // When attaching to an already-running local gateway after this
                // client's binary was replaced on disk, connect directly to the
                // local Unix socket instead of spawning a stdio bridge.
                let stopped =
                    direct_socket_connection(&root, first, &mut receiver, &unsub_tx, &mut unsub_rx)
                        .await;
                if stopped {
                    return Ok(());
                }
            }
            Err(error) => {
                // The caller stopped waiting; there is no one left to tell.
                first.reply.send(Err(error)).ignore();
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
async fn direct_socket_connection(
    root: &std::path::Path,
    first: Call,
    receiver: &mut mpsc::Receiver<Call>,
    unsub_tx: &mpsc::UnboundedSender<uuid::Uuid>,
    unsub_rx: &mut mpsc::UnboundedReceiver<uuid::Uuid>,
) -> bool {
    match crate::service::connect(root, false, false).await {
        Ok(stream) => {
            let (reader, writer) = stream.into_split();
            let (stopped, pending) =
                connection_io(reader, writer, Some(first), receiver, unsub_tx, unsub_rx).await;
            for (_, sender) in pending.lock().await.drain() {
                sender
                    .send(Err(ClientError::Lost { diagnostics: None }))
                    .ignore();
            }
            stopped
        }
        Err(_) => {
            first
                .reply
                .send(Err(ClientError::Launch(
                    crate::transport::LaunchError::ExecutableReplaced,
                )))
                .ignore();
            false
        }
    }
}
async fn connection(
    mut child: tokio::process::Child,
    first: Call,
    receiver: &mut mpsc::Receiver<Call>,
    unsub_tx: &mpsc::UnboundedSender<uuid::Uuid>,
    unsub_rx: &mut mpsc::UnboundedReceiver<uuid::Uuid>,
) -> Result<bool> {
    let stdin = child.stdin.take().ok_or(ClientError::Pipe("stdin"))?;
    let stdout = child.stdout.take().ok_or(ClientError::Pipe("stdout"))?;
    let mut stderr = child.stderr.take().ok_or(ClientError::Pipe("stderr"))?;
    let mut diagnostics = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut tail = std::collections::VecDeque::with_capacity(8192);
        let mut bytes = [0; 1024];
        while let Ok(count) = stderr.read(&mut bytes).await {
            if count == 0 {
                break;
            }
            tail.extend(&bytes[..count]);
            while tail.len() > 8192 {
                tail.pop_front();
            }
        }
        String::from_utf8_lossy(&tail.into_iter().collect::<Vec<_>>())
            .trim()
            .to_owned()
    });
    let (stopped, pending) =
        connection_io(stdout, stdin, Some(first), receiver, unsub_tx, unsub_rx).await;
    // The connection already failed; a child that already exited needs no kill.
    child.kill().await.ignore();
    let detail = tokio::time::timeout(std::time::Duration::from_secs(1), &mut diagnostics)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    diagnostics.abort();
    for (_, sender) in pending.lock().await.drain() {
        let lost = ClientError::Lost {
            diagnostics: (!detail.is_empty()).then(|| Diagnostics(detail.clone())),
        };
        // The caller stopped waiting; there is no one left to tell.
        sender.send(Err(lost)).ignore();
    }
    Ok(stopped)
}

async fn connection_io<R, W>(
    mut stdout: R,
    mut stdin: W,
    mut next: Option<Call>,
    receiver: &mut mpsc::Receiver<Call>,
    unsub_tx: &mpsc::UnboundedSender<uuid::Uuid>,
    unsub_rx: &mut mpsc::UnboundedReceiver<uuid::Uuid>,
) -> (bool, Pending)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let subscriptions: Subscriptions = Arc::new(Mutex::new(HashMap::new()));
    let wire_subs: WireSubscriptions = Arc::new(Mutex::new(HashSet::new()));
    let reads = pending.clone();
    let subs = subscriptions.clone();
    let wire_subs_reader = wire_subs.clone();
    let auto_unsub = unsub_tx.clone();
    let mut reader = tokio::spawn(async move {
        while let Some(response) =
            crate::transport::read_frame::<Response<Reply>>(&mut stdout).await?
        {
            match response.body {
                Reply::EventPush(event) => {
                    let sink = subs.lock().await.get(&response.id).cloned();
                    if let Some(sink) = sink
                        && sink.try_send(PushEvent::Event(Box::new(event))).is_err()
                    {
                        subs.lock().await.remove(&response.id);
                        auto_unsub.send(response.id).ignore();
                    }
                }
                Reply::SubscriptionResync { last_event } => {
                    wire_subs_reader.lock().await.remove(&response.id);
                    if let Some(sink) = subs.lock().await.remove(&response.id) {
                        // A dropped or full consumer already triggers reconnect/resync.
                        sink.try_send(PushEvent::ResyncRequired { last_event })
                            .ignore();
                    }
                }
                body => {
                    let is_subscribed = matches!(body, Reply::Subscribed { .. });
                    if matches!(body, Reply::ResyncRequired { .. } | Reply::Error(_)) {
                        subs.lock().await.remove(&response.id);
                        wire_subs_reader.lock().await.remove(&response.id);
                    }
                    let delivered = reads
                        .lock()
                        .await
                        .remove(&response.id)
                        .is_some_and(|sender| sender.send(Ok(body)).is_ok());
                    if is_subscribed && !delivered {
                        subs.lock().await.remove(&response.id);
                        auto_unsub.send(response.id).ignore();
                    }
                }
            }
        }
        Ok::<(), crate::transport::FrameError>(())
    });
    let mut stopped = false;
    loop {
        if let Some(call) = next.take() {
            let Call {
                request,
                reply: sender,
                push,
            } = call;
            let mut outstanding = pending.lock().await;
            outstanding.retain(|_, sender| !sender.is_closed());
            if outstanding.len() >= 32 {
                // The caller stopped waiting; there is no one left to tell.
                sender.send(Err(ClientError::Busy)).ignore();
                continue;
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = outstanding.entry(request.id)
            {
                entry.insert(sender);
            } else {
                // The caller stopped waiting; there is no one left to tell.
                sender.send(Err(ClientError::InFlight)).ignore();
                continue;
            }
            drop(outstanding);
            if let Some(push_tx) = push {
                subscriptions.lock().await.insert(request.id, push_tx);
                wire_subs.lock().await.insert(request.id);
            }
            if let Command::Unsubscribe { subscription } = &request.body {
                subscriptions.lock().await.remove(subscription);
                wire_subs.lock().await.remove(subscription);
            }
            stopped |= matches!(request.body, Command::Shutdown);
            if !matches!(
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    crate::transport::write_frame(&mut stdin, &request)
                )
                .await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
        tokio::select! {
            _result = &mut reader => break,
            incoming = receiver.recv() => { next = incoming; if next.is_none() { break; } }
            Some(sub_id) = unsub_rx.recv() => {
                subscriptions.lock().await.remove(&sub_id);
                if wire_subs.lock().await.remove(&sub_id) {
                    let unsub = Request {
                        id: uuid::Uuid::new_v4(),
                        body: Command::Unsubscribe { subscription: sub_id },
                    };
                    if !matches!(
                        tokio::time::timeout(
                            std::time::Duration::from_secs(10),
                            crate::transport::write_frame(&mut stdin, &unsub)
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        break;
                    }
                }
            }
        }
    }
    reader.abort();
    // Drop subscription channels so push consumers observe disconnection and resync.
    subscriptions.lock().await.clear();
    wire_subs.lock().await.clear();
    (stopped, pending)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::gateway::{Gateway, serve_connection};
    use a206_core::Mode;

    pub(crate) fn duplex_client(
        gw: &Gateway,
    ) -> (
        Client,
        tokio::task::JoinHandle<std::result::Result<(), crate::gateway::GatewayError>>,
        tokio::task::JoinHandle<()>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        let server_task = tokio::spawn(serve_connection(gw.clone(), server_read, server_write));
        let (client_read, client_write) = tokio::io::split(client_io);
        let (sender, mut receiver) = mpsc::channel(32);
        let (unsubscribe, mut unsub_rx) = mpsc::unbounded_channel();
        let unsub_worker = unsubscribe.clone();
        let client_task = tokio::spawn(async move {
            let (_stopped, _pending) = connection_io(
                client_read,
                client_write,
                None,
                &mut receiver,
                &unsub_worker,
                &mut unsub_rx,
            )
            .await;
        });
        (
            Client {
                sender,
                unsubscribe,
            },
            server_task,
            client_task,
        )
    }

    #[tokio::test]
    async fn dropped_and_overflowed_streams_unsubscribe_without_exhausting_slots() {
        let dir = tempfile::tempdir().unwrap();
        let gw = Gateway::open(dir.path()).unwrap();
        let (client, server_task, client_task) = duplex_client(&gw);

        let Reply::Thread(thread) = client
            .call(Command::CreateThread {
                title: "Seed".into(),
                mode: Mode::Chat,
            })
            .await
            .unwrap()
        else {
            panic!("expected thread");
        };

        // 1. Drop PushReceiver before any event arrives across 20 cycles
        //    (exceeding MAX_CONN_SUBSCRIPTIONS = 16).
        for i in 0..20 {
            let sub = client
                .subscribe(0)
                .await
                .unwrap_or_else(|e| panic!("subscribe #{i} failed: {e}"));
            let ClientSubscription::Subscribed { events, .. } = sub else {
                panic!("expected Subscribed");
            };
            drop(events);
            // Round-trip an RPC to guarantee the queued Unsubscribe frame has been
            // processed on the server before the next iteration.
            let reply = client
                .call(Command::RenameThread {
                    id: thread.id,
                    title: format!("Drop-before-event {i}"),
                })
                .await
                .unwrap();
            assert_eq!(reply, Reply::Ok);
        }

        // 2. Overflow a consumer's 256-item push buffer while keeping its
        //    PushReceiver alive; reader must drop the sink and send Unsubscribe.
        let mut overflowed_receivers = Vec::new();
        for round in 0..18 {
            let since = gw.last_event_sequence();
            let sub = client
                .subscribe(since)
                .await
                .unwrap_or_else(|e| panic!("overflow subscribe #{round} failed: {e}"));
            let ClientSubscription::Subscribed { events, .. } = sub else {
                panic!("expected Subscribed");
            };
            overflowed_receivers.push(events);
            // Generate >256 live events in one transaction so the unread channel overflows.
            {
                let mut store = gw.store_for_test();
                store
                    .persist_all(vec![
                        a206_core::EventKind::ThreadChanged { id: thread.id };
                        270
                    ])
                    .unwrap();
            }
            // Wait briefly for the reader to observe the overflow and send Unsubscribe,
            // then round-trip an RPC so serve_connection processes it before the next round.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let reply = client
                .call(Command::RenameThread {
                    id: thread.id,
                    title: format!("Overflow round {round}"),
                })
                .await
                .unwrap();
            assert_eq!(reply, Reply::Ok);
        }
        drop(overflowed_receivers);
        drop(client);
        tokio::time::timeout(std::time::Duration::from_secs(5), client_task)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), server_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_socket_fallback_reconnects_to_running_local_gateway() {
        let dir = tempfile::tempdir().unwrap();
        let gw = Gateway::open(dir.path()).unwrap();
        let sock_path = dir.path().join("gateway.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

        let server_gw = gw.clone();
        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, write_half) = stream.into_split();
            serve_connection(server_gw, read_half, write_half).await
        });

        let (sender, mut receiver) = mpsc::channel(8);
        let (unsub_tx, mut unsub_rx) = mpsc::unbounded_channel();
        let root = dir.path().to_path_buf();
        let client_task = tokio::spawn(async move {
            let first = receiver.recv().await.unwrap();
            direct_socket_connection(&root, first, &mut receiver, &unsub_tx, &mut unsub_rx).await;
        });

        let (reply_tx, reply_rx) = oneshot::channel();
        sender
            .send(Call {
                request: Request {
                    id: uuid::Uuid::new_v4(),
                    body: Command::GatewayStatus,
                },
                reply: reply_tx,
                push: None,
            })
            .await
            .unwrap();
        let reply = reply_rx.await.unwrap().unwrap();
        assert!(matches!(reply, Reply::Gateway(_)));

        drop(sender);
        tokio::time::timeout(std::time::Duration::from_secs(5), client_task)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), server_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
