//! Dedicated gateway I/O worker. Reconnect unsent work; never repeat an accepted mutation.
use a206_core::{Command, ErrorKind, Event, Ignore, Reply};
use a206_protocol::{Request, Response};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::sync::{Mutex, mpsc, oneshot};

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
        events: mpsc::Receiver<PushEvent>,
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
#[derive(Clone)]
pub struct Client {
    sender: mpsc::Sender<Call>,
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
        std::thread::spawn(move || {
            let result = tokio::runtime::Runtime::new()
                .map_err(ClientError::Runtime)
                .and_then(|runtime| runtime.block_on(run(root, remote, receiver, start, explicit)));
            if let Err(error) = result {
                crate::error::handle("gateway_connection", &error);
            }
        });
        Self { sender }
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
                events: push_rx,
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
    mut start: bool,
    mut explicit: bool,
) -> Result<()> {
    while let Some(first) = receiver.recv().await {
        let child = crate::transport::gateway_command(&root, remote.as_deref(), start, explicit)
            .map_err(ClientError::Launch)
            .and_then(|mut command| command.spawn().map_err(ClientError::Spawn));
        // Only initial connection or an explicit user Start may launch a service.
        start = false;
        explicit = false;
        match child {
            Ok(child) => {
                let stopped = connection(child, first, &mut receiver).await?;
                // An explicit stop remains stopped until the user reconnects the client.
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
async fn connection(
    mut child: tokio::process::Child,
    first: Call,
    receiver: &mut mpsc::Receiver<Call>,
) -> Result<bool> {
    let mut stdin = child.stdin.take().ok_or(ClientError::Pipe("stdin"))?;
    let mut stdout = child.stdout.take().ok_or(ClientError::Pipe("stdout"))?;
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
    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let subscriptions: Subscriptions = Arc::new(Mutex::new(HashMap::new()));
    let reads = pending.clone();
    let subs = subscriptions.clone();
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
                    }
                }
                Reply::SubscriptionResync { last_event } => {
                    if let Some(sink) = subs.lock().await.remove(&response.id) {
                        // A dropped or full consumer already triggers reconnect/resync.
                        sink.try_send(PushEvent::ResyncRequired { last_event })
                            .ignore();
                    }
                }
                body => {
                    if matches!(body, Reply::ResyncRequired { .. } | Reply::Error(_)) {
                        subs.lock().await.remove(&response.id);
                    }
                    if let Some(sender) = reads.lock().await.remove(&response.id) {
                        // The caller stopped waiting; there is no one left to tell.
                        sender.send(Ok(body)).ignore();
                    }
                }
            }
        }
        Ok::<(), crate::transport::FrameError>(())
    });
    let mut next = Some(first);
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
            }
            if let Command::Unsubscribe { subscription } = &request.body {
                subscriptions.lock().await.remove(subscription);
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
        }
    }
    reader.abort();
    // Drop subscription channels so push consumers observe disconnection and resync.
    subscriptions.lock().await.clear();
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
