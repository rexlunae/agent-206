//! User-owned gateway lifecycle, shared by desktop, web bridge and CLI.
//! This actor runs outside the UI executor and never exposes its controls as agent tools.
use crate::client::Client;
use a206_core::{
    Command, ErrorKind, ErrorReport, GatewayAction, GatewayInfo, GatewayPhase, GatewayReport,
    Ignore, Reply,
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Why a lifecycle action or gateway call failed.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    /// The gateway ran the command and reported this failure.
    #[error(transparent)]
    Rejected(ErrorReport),
    #[error(transparent)]
    Client(#[from] crate::client::ClientError),
    #[error(transparent)]
    Service(#[from] crate::service::ServiceError),
    #[error("gateway did not return status; update the gateway executable")]
    NoStatus,
    #[error("gateway did not acknowledge shutdown")]
    NoShutdownAck,
    #[error("gateway did not acknowledge drain change")]
    NoDrainAck,
    #[error(
        "running gateway is an older build that cannot drain gracefully while {active} background task(s) are active; wait until idle or restart immediately"
    )]
    DrainUnsupported { active: usize },
    #[error("control request ID reused with a different operation")]
    ReusedId,
    #[error(
        "control receipt limit reached; reopen the controller before submitting more lifecycle changes"
    )]
    ReceiptLimit,
    #[error("gateway operation timed out; check status before retrying")]
    Timeout(#[source] tokio::time::error::Elapsed),
    #[error("gateway controller unavailable")]
    Unavailable,
    #[error("gateway controller disconnected")]
    Disconnected,
    #[error(
        "this client's executable was replaced or removed on disk; relaunch Agent 206 or restart this local gateway from a terminal"
    )]
    ClientExecutableReplaced,
    #[error("could not locate this client's executable to start the local gateway")]
    ClientExecutable(#[source] std::io::Error),
    #[error("{lock} lock poisoned")]
    Poisoned { lock: &'static str },
}
impl crate::error::Classified for ControlError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            // `transparent` hides these from the chain, so classify them here.
            Self::Rejected(report) => return Some(report.kind).filter(|k| *k != ErrorKind::Other),
            Self::Client(error) => return crate::error::classify(error),
            Self::Service(error) => return crate::error::classify(error),
            Self::NoStatus | Self::NoShutdownAck | Self::NoDrainAck => ErrorKind::Protocol,
            Self::DrainUnsupported { .. } | Self::ReusedId => ErrorKind::Conflict,
            Self::ReceiptLimit
            | Self::Unavailable
            | Self::Disconnected
            | Self::ClientExecutableReplaced => ErrorKind::Unavailable,
            Self::Timeout(_) => ErrorKind::Timeout,
            Self::Poisoned { .. } | Self::ClientExecutable(_) => ErrorKind::Internal,
        })
    }
}
type Result<T, E = ControlError> = std::result::Result<T, E>;
const CONTROL_LOCK: &str = "gateway connection";

const CONTROL_TIMEOUT: Duration = Duration::from_secs(25);
const DRAIN_POLL: Duration = Duration::from_millis(500);
const DRAIN_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
type ControlCall = (
    uuid::Uuid,
    GatewayAction,
    oneshot::Sender<Result<GatewayReport>>,
);
enum DrainNotice {
    Ready(u64),
    CancelledExternally(u64),
    Failed(u64, ErrorReport),
}

#[derive(Clone)]
pub struct GatewayController {
    client: Arc<Mutex<Client>>,
    controls: mpsc::Sender<ControlCall>,
}
impl GatewayController {
    pub fn new(root: PathBuf, remote: Option<String>) -> Self {
        Self::create(root, remote, true)
    }
    pub fn attach(root: PathBuf, remote: Option<String>) -> Self {
        Self::create(root, remote, false)
    }
    fn create(root: PathBuf, remote: Option<String>, auto_start: bool) -> Self {
        let client = Arc::new(Mutex::new(if auto_start {
            Client::start(root.clone(), remote.clone())
        } else {
            Client::attach(root.clone(), remote.clone())
        }));
        let (controls, mut receiver) = mpsc::channel::<ControlCall>(32);
        let shared = client.clone();
        std::thread::spawn(move || {
            let runtime = match tokio::runtime::Runtime::new() {
                Ok(runtime) => runtime,
                Err(error) => {
                    // Callers see the controller as unavailable; the cause is logged here.
                    crate::error::handle("gateway_controller", &error);
                    return;
                }
            };
            runtime.block_on(async move {
                let mut stopped = remote.is_none() && crate::service::is_stopped(&root);
                let mut receipts =
                    std::collections::BTreeMap::<uuid::Uuid, (GatewayAction, GatewayReport)>::new();
                let (drain_tx, mut drain_rx) = mpsc::channel::<DrainNotice>(8);
                let mut drain_gen: u64 = 0;
                let mut pending_restart: Option<(u64, CancellationToken)> = None;
                let mut restart_failure: Option<ErrorReport> = None;
                let cancel_pending = |pending: &mut Option<(u64, CancellationToken)>| {
                    if let Some((_, token)) = pending.take() {
                        token.cancel();
                    }
                };
                loop {
                    tokio::select! {
                        Some(notice) = drain_rx.recv() => {
                            match notice {
                                DrainNotice::Ready(generation)
                                    if pending_restart.as_ref().is_some_and(|(g, _)| *g == generation) =>
                                {
                                    pending_restart = None;
                                    let outcome = tokio::time::timeout(
                                        CONTROL_TIMEOUT,
                                        manage(&shared, &root, &remote, GatewayAction::Restart, &mut stopped),
                                    )
                                    .await;
                                    match outcome {
                                        Ok(Ok(_)) => {
                                            restart_failure = None;
                                        }
                                        Ok(Err(error)) => {
                                            if !stopped {
                                                // Reopen admission if the daemon was not stopped
                                                // (for example, the client executable changed
                                                // while draining) so work is not left paused.
                                                cancel_drain_best_effort(&shared, &root, &remote)
                                                    .await;
                                            }
                                            let report = crate::error::correlated(
                                                "gateway_restart_when_idle",
                                                uuid::Uuid::new_v4(),
                                                &error,
                                            );
                                            restart_failure = Some(report);
                                        }
                                        Err(elapsed) => {
                                            if !stopped {
                                                cancel_drain_best_effort(&shared, &root, &remote)
                                                    .await;
                                            }
                                            let report = crate::error::correlated(
                                                "gateway_restart_when_idle",
                                                uuid::Uuid::new_v4(),
                                                &ControlError::Timeout(elapsed),
                                            );
                                            restart_failure = Some(report);
                                        }
                                    }
                                }
                                DrainNotice::CancelledExternally(generation)
                                    if pending_restart.as_ref().is_some_and(|(g, _)| *g == generation) =>
                                {
                                    pending_restart = None;
                                }
                                DrainNotice::Failed(generation, report)
                                    if pending_restart.as_ref().is_some_and(|(g, _)| *g == generation) =>
                                {
                                    pending_restart = None;
                                    if !stopped {
                                        cancel_drain_best_effort(&shared, &root, &remote).await;
                                    }
                                    restart_failure = Some(report);
                                }
                                _ => {}
                            }
                        }
                        call = receiver.recv() => {
                            let Some((id, action, response)) = call else {
                                cancel_pending(&mut pending_restart);
                                break;
                            };
                            let mutation = matches!(
                                action,
                                GatewayAction::Start
                                    | GatewayAction::Stop
                                    | GatewayAction::Restart
                                    | GatewayAction::RestartWhenIdle
                                    | GatewayAction::CancelRestart
                            );
                            if mutation {
                                if let Some((previous, report)) = receipts.get(&id) {
                                    // The caller stopped waiting; there is no one left to tell.
                                    response
                                        .send(if *previous == action {
                                            Ok(report.clone())
                                        } else {
                                            Err(ControlError::ReusedId)
                                        })
                                        .ignore();
                                    continue;
                                }
                                if receipts.len() >= 4096 {
                                    // The caller stopped waiting; there is no one left to tell.
                                    response.send(Err(ControlError::ReceiptLimit)).ignore();
                                    continue;
                                }
                            }
                            if mutation {
                                restart_failure = None;
                            }
                            if matches!(
                                action,
                                GatewayAction::Stop
                                    | GatewayAction::Restart
                                    | GatewayAction::CancelRestart
                            ) {
                                cancel_pending(&mut pending_restart);
                            }
                            let outcome = if action == GatewayAction::RestartWhenIdle {
                                if pending_restart.is_some() {
                                    tokio::time::timeout(
                                        CONTROL_TIMEOUT,
                                        manage(
                                            &shared,
                                            &root,
                                            &remote,
                                            GatewayAction::Status,
                                            &mut stopped,
                                        ),
                                    )
                                    .await
                                } else {
                                    let outcome = tokio::time::timeout(
                                        CONTROL_TIMEOUT,
                                        begin_restart_when_idle(
                                            &shared,
                                            &root,
                                            &remote,
                                            &mut stopped,
                                        ),
                                    )
                                    .await;
                                    match outcome {
                                        Ok(Ok(IdleRestart::Draining(info))) => {
                                            drain_gen = drain_gen.wrapping_add(1);
                                            let generation = drain_gen;
                                            let token = CancellationToken::new();
                                            pending_restart = Some((generation, token.clone()));
                                            spawn_drain_watcher(
                                                root.clone(),
                                                remote.clone(),
                                                generation,
                                                token,
                                                drain_tx.clone(),
                                            );
                                            Ok(Ok(Some(info)))
                                        }
                                        Ok(Ok(IdleRestart::Completed(info))) => Ok(Ok(info)),
                                        Ok(Err(error)) => Ok(Err(error)),
                                        Err(elapsed) => Err(elapsed),
                                    }
                                }
                            } else {
                                tokio::time::timeout(
                                    CONTROL_TIMEOUT,
                                    manage(&shared, &root, &remote, action, &mut stopped),
                                )
                                .await
                            };
                            let result = outcome
                                .unwrap_or_else(|elapsed| Err(ControlError::Timeout(elapsed)));
                            let is_pending = pending_restart.is_some();
                            let report = match result {
                                Ok(info) => GatewayReport::new(
                                    target(&root, &remote),
                                    if info.is_some() {
                                        GatewayPhase::Running
                                    } else {
                                        GatewayPhase::Stopped
                                    },
                                    info,
                                    if action == GatewayAction::Status {
                                        restart_failure.clone()
                                    } else {
                                        None
                                    },
                                )
                                .with_pending_restart(is_pending),
                                Err(error) => {
                                    // A persisted local stop is authoritative even for another client's stop.
                                    let known_stopped = stopped
                                        || (remote.is_none() && crate::service::is_stopped(&root));
                                    GatewayReport::new(
                                        target(&root, &remote),
                                        if known_stopped {
                                            GatewayPhase::Stopped
                                        } else {
                                            GatewayPhase::Offline
                                        },
                                        None,
                                        if action == GatewayAction::Status && known_stopped {
                                            None
                                        } else {
                                            Some(crate::error::correlated(action.name(), id, &error))
                                        },
                                    )
                                    .with_pending_restart(is_pending)
                                }
                            };
                            if mutation {
                                receipts.insert(id, (action, report.clone()));
                            }
                            // The caller stopped waiting; there is no one left to tell.
                            response.send(Ok(report)).ignore();
                        }
                    }
                }
            });
        });
        Self { client, controls }
    }
    pub async fn control(&self, action: GatewayAction) -> Result<GatewayReport> {
        self.control_with_id(uuid::Uuid::new_v4(), action).await
    }
    pub async fn control_with_id(
        &self,
        id: uuid::Uuid,
        action: GatewayAction,
    ) -> Result<GatewayReport> {
        let (sender, receiver) = oneshot::channel();
        self.controls
            .send((id, action, sender))
            .await
            .map_err(|_| ControlError::Unavailable)?;
        receiver.await.map_err(|_| ControlError::Disconnected)?
    }
    pub async fn call(&self, command: Command) -> Result<Reply> {
        Ok(current(&self.client)?.call(command).await?)
    }
    pub async fn call_with_id(&self, id: uuid::Uuid, command: Command) -> Result<Reply> {
        Ok(current(&self.client)?.call_with_id(id, command).await?)
    }
    /// The gateway's events from the one after `since` on (GW-008). They end
    /// with the connection.
    pub async fn subscribe(&self, since: u64) -> Result<crate::client::ClientSubscription> {
        Ok(current(&self.client)?.subscribe(since).await?)
    }
}
fn target(root: &std::path::Path, remote: &Option<String>) -> String {
    remote
        .clone()
        .unwrap_or_else(|| format!("Local · {}", root.display()))
}
fn current(shared: &Mutex<Client>) -> Result<Client> {
    Ok(shared
        .lock()
        .map_err(|_| ControlError::Poisoned { lock: CONTROL_LOCK })?
        .clone())
}
fn replace(shared: &Mutex<Client>, client: Client) -> Result<()> {
    *shared
        .lock()
        .map_err(|_| ControlError::Poisoned { lock: CONTROL_LOCK })? = client;
    Ok(())
}
async fn probe(client: Client) -> Result<GatewayInfo> {
    match client.call(Command::GatewayStatus).await? {
        Reply::Gateway(info) => Ok(info),
        Reply::Error(report) => Err(ControlError::Rejected(report)),
        _ => Err(ControlError::NoStatus),
    }
}
async fn stop(
    shared: &Mutex<Client>,
    root: &std::path::Path,
    remote: &Option<String>,
) -> Result<()> {
    let _lifecycle = if remote.is_none() {
        Some(crate::service::lifecycle_guard(root).await?)
    } else {
        None
    };
    if remote.is_none() {
        loop {
            if crate::service::stop_if_offline(root)? {
                replace(shared, Client::attach(root.into(), None))?;
                return Ok(());
            }
            // A starting daemon may own the profile lock before binding its
            // socket. Wait for it rather than mistaking that gap for an offline
            // profile, or starting another daemon to deliver the stop request.
            // Readiness must not require the newer status command: older
            // gateways may close a connection on that unknown enum variant,
            // while still supporting the established Shutdown command.
            if crate::service::is_ready(root).await {
                break;
            }
            replace(shared, Client::attach(root.into(), None))?;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let shutdown = match current(shared)?.call(Command::Shutdown).await {
        Ok(Reply::Ok) => Ok(()),
        Ok(Reply::Error(report)) => Err(ControlError::Rejected(report)),
        Ok(_) => Err(ControlError::NoShutdownAck),
        Err(error) => Err(error.into()),
    };
    if let Err(error) = shutdown {
        // Another local controller can finish stop between our status probe and
        // shutdown write. Verify both its durable intent and released ownership;
        // a lost connection alone is never evidence of a successful stop.
        if remote.is_some() || !crate::service::is_stopped(root) {
            return Err(error);
        }
        loop {
            if crate::service::stop_if_offline(root)? {
                replace(shared, Client::attach(root.into(), None))?;
                return Ok(());
            }
            if !crate::service::is_stopped(root) {
                return Err(error);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    // Do not race restart against the previous process's socket and store lock.
    loop {
        let client = Client::attach(root.into(), remote.clone());
        if probe(client).await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if remote.is_none() {
        loop {
            // Older gateways do not persist stop intent themselves. Do so
            // under released ownership before acknowledging their shutdown.
            if crate::service::stop_if_offline(root)? {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    replace(shared, Client::attach(root.into(), remote.clone()))?;
    Ok(())
}
enum IdleRestart {
    Draining(GatewayInfo),
    Completed(Option<GatewayInfo>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainPoll {
    Continue,
    Ready,
    Aborted,
}

fn drain_poll_decision(info: &GatewayInfo) -> DrainPoll {
    if info.accepting_work == Some(true) {
        DrainPoll::Aborted
    } else if info.active_work() == 0 {
        DrainPoll::Ready
    } else {
        DrainPoll::Continue
    }
}

/// Polls a draining gateway until active work reaches zero, then asks the
/// controller actor to execute the restart. Exits promptly on cancellation,
/// if another client cancels the drain, or if a bounded probe fails.
fn spawn_drain_watcher(
    root: PathBuf,
    remote: Option<String>,
    generation: u64,
    cancel: CancellationToken,
    notify: mpsc::Sender<DrainNotice>,
) {
    // Deliberately detached on the controller's own Tokio runtime: bounded by
    // `cancel` (cancelled on CancelRestart, Stop, Restart, or controller exit)
    // and by `DRAIN_PROBE_TIMEOUT` on every probe.
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(DRAIN_POLL) => {}
            }
            let client = Client::attach(root.clone(), remote.clone());
            let probed = tokio::select! {
                _ = cancel.cancelled() => return,
                result = tokio::time::timeout(DRAIN_PROBE_TIMEOUT, probe(client)) => result,
            };
            match probed {
                Ok(Ok(info)) => match drain_poll_decision(&info) {
                    DrainPoll::Aborted => {
                        notify
                            .send(DrainNotice::CancelledExternally(generation))
                            .await
                            .ignore();
                        return;
                    }
                    DrainPoll::Ready => {
                        notify.send(DrainNotice::Ready(generation)).await.ignore();
                        return;
                    }
                    DrainPoll::Continue => {}
                },
                Ok(Err(error)) => {
                    let report = crate::error::correlated(
                        "gateway_restart_when_idle",
                        uuid::Uuid::new_v4(),
                        &error,
                    );
                    notify
                        .send(DrainNotice::Failed(generation, report))
                        .await
                        .ignore();
                    return;
                }
                Err(elapsed) => {
                    let report = crate::error::correlated(
                        "gateway_restart_when_idle",
                        uuid::Uuid::new_v4(),
                        &ControlError::Timeout(elapsed),
                    );
                    notify
                        .send(DrainNotice::Failed(generation, report))
                        .await
                        .ignore();
                    return;
                }
            }
        }
    });
}

/// Best-effort `Command::CancelDrain` used when a controller-owned deferred
/// restart aborts without stopping the daemon, so the gateway does not stay
/// stuck refusing new work. Always uses a fresh attach-only client (never a
/// `Client::launch` handle) and honors any durable local stop marker so cleanup
/// can never restart a stopped gateway.
async fn cancel_drain_best_effort(
    shared: &Mutex<Client>,
    root: &std::path::Path,
    remote: &Option<String>,
) {
    if remote.is_none() && crate::service::is_stopped(root) {
        // Ensure subsequent polling cannot retain a prior launch-capable handle.
        replace(shared, Client::attach(root.into(), remote.clone())).ignore();
        return;
    }
    let client = Client::attach(root.into(), remote.clone());
    cancel_drain_on_client(&client).await;
}

async fn cancel_drain_on_client(client: &Client) {
    match tokio::time::timeout(DRAIN_PROBE_TIMEOUT, client.call(Command::CancelDrain)).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not cancel drain after deferred restart aborted"
            );
        }
        Err(elapsed) => {
            tracing::warn!(
                error = &elapsed as &dyn std::error::Error,
                "timed out cancelling drain after deferred restart aborted"
            );
        }
    }
}

/// Whether this client process's own executable on disk was replaced or removed
/// since startup, meaning it cannot spawn a fresh local gateway bridge itself.
pub fn client_executable_replaced() -> bool {
    a206_sandbox::executable_replaced()
}

/// Verify that this client process can still launch a local gateway bridge
/// before draining or stopping the currently running local daemon.
fn ensure_local_launchable(remote: &Option<String>) -> Result<()> {
    ensure_local_launchable_with(remote, a206_sandbox::helper_executable)
}

fn ensure_local_launchable_with(
    remote: &Option<String>,
    resolve: impl FnOnce() -> std::result::Result<PathBuf, a206_sandbox::SandboxError>,
) -> Result<()> {
    if remote.is_some() {
        return Ok(());
    }
    match resolve() {
        Ok(_) => Ok(()),
        Err(a206_sandbox::SandboxError::ExecutableReplaced { .. }) => {
            Err(ControlError::ClientExecutableReplaced)
        }
        Err(a206_sandbox::SandboxError::HelperExe(source)) => {
            Err(ControlError::ClientExecutable(source))
        }
        Err(_) => Ok(()),
    }
}

async fn begin_restart_when_idle(
    shared: &Mutex<Client>,
    root: &std::path::Path,
    remote: &Option<String>,
    stopped: &mut bool,
) -> Result<IdleRestart> {
    ensure_local_launchable(remote)?;
    if current(shared)?.is_closed() {
        replace(shared, Client::attach(root.into(), remote.clone()))?;
    }
    // If no gateway is running (stopped or offline), proceed directly to Restart.
    let info = match probe(current(shared)?).await {
        Ok(info) => info,
        Err(_) => {
            let restarted = manage(shared, root, remote, GatewayAction::Restart, stopped).await?;
            return Ok(IdleRestart::Completed(restarted));
        }
    };
    // Older gateways without a build identifier do not understand Command::Drain.
    if info.build.is_none() {
        if info.active_work() == 0 {
            let restarted = manage(shared, root, remote, GatewayAction::Restart, stopped).await?;
            return Ok(IdleRestart::Completed(restarted));
        }
        return Err(ControlError::DrainUnsupported {
            active: info.active_work(),
        });
    }
    // Close admission FIRST on drain-capable gateways before deciding whether
    // the gateway is idle, so new work cannot slip in between probe and Shutdown.
    match current(shared)?.call(Command::Drain).await {
        Ok(Reply::Ok) => {}
        Ok(Reply::Error(report)) => return Err(ControlError::Rejected(report)),
        Ok(_) => return Err(ControlError::NoDrainAck),
        Err(_) => {
            // Re-attach so an older gateway closing the socket on an unknown
            // command does not leave subsequent status/restart calls broken.
            replace(shared, Client::attach(root.into(), remote.clone()))?;
            if info.active_work() == 0 {
                let restarted =
                    manage(shared, root, remote, GatewayAction::Restart, stopped).await?;
                return Ok(IdleRestart::Completed(restarted));
            }
            return Err(ControlError::DrainUnsupported {
                active: info.active_work(),
            });
        }
    }
    let updated = probe(current(shared)?).await?;
    *stopped = false;
    if updated.active_work() == 0 {
        let restarted = manage(shared, root, remote, GatewayAction::Restart, stopped).await?;
        return Ok(IdleRestart::Completed(restarted));
    }
    Ok(IdleRestart::Draining(updated))
}

async fn manage(
    shared: &Mutex<Client>,
    root: &std::path::Path,
    remote: &Option<String>,
    action: GatewayAction,
    stopped: &mut bool,
) -> Result<Option<GatewayInfo>> {
    match action {
        GatewayAction::Status => {
            if current(shared)?.is_closed() {
                replace(shared, Client::attach(root.into(), remote.clone()))?;
            }
        }
        GatewayAction::Start => {
            if let Ok(info) = probe(current(shared)?).await {
                *stopped = false;
                return Ok(Some(info));
            }
            ensure_local_launchable(remote)?;
            *stopped = false;
            replace(shared, Client::launch(root.into(), remote.clone()))?;
        }
        GatewayAction::Reconnect => replace(shared, Client::attach(root.into(), remote.clone()))?,
        GatewayAction::CancelRestart => {
            if current(shared)?.is_closed() {
                replace(shared, Client::attach(root.into(), remote.clone()))?;
            }
            match current(shared)?.call(Command::CancelDrain).await {
                Ok(Reply::Ok) => {}
                Ok(Reply::Error(report)) => return Err(ControlError::Rejected(report)),
                Ok(_) => return Err(ControlError::NoDrainAck),
                Err(error) => return Err(error.into()),
            }
        }
        GatewayAction::RestartWhenIdle => {
            // Handled in the actor loop before manage() is called.
            if current(shared)?.is_closed() {
                replace(shared, Client::attach(root.into(), remote.clone()))?;
            }
        }
        GatewayAction::Stop | GatewayAction::Restart => {
            if action == GatewayAction::Restart {
                ensure_local_launchable(remote)?;
            }
            if current(shared)?.is_closed() {
                replace(shared, Client::attach(root.into(), remote.clone()))?;
            }
            let reachable = remote.is_some() && probe(current(shared)?).await.is_ok();
            if remote.is_none() || reachable || !*stopped {
                // Older gateways can acknowledge Shutdown even if they do not
                // implement the newer status reply. Never infer a PID to kill.
                stop(shared, root, remote).await?;
            }
            *stopped = true;
            if action == GatewayAction::Stop {
                return Ok(None);
            }
            *stopped = false;
            replace(shared, Client::launch(root.into(), remote.clone()))?;
        }
    }
    let info = probe(current(shared)?).await?;
    *stopped = false;
    Ok(Some(info))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(
        active_runs: usize,
        active_downloads: usize,
        active_background: usize,
        accepting_work: Option<bool>,
    ) -> GatewayInfo {
        GatewayInfo {
            pid: 1,
            version: "0.1.0".into(),
            protocol: a206_protocol::VERSION,
            uptime_seconds: 10,
            data_dir: "/tmp/gw".into(),
            active_runs,
            active_downloads,
            accepting_work,
            vault_paired: Some(true),
            tool_defaults: true,
            build: Some(a206_core::BUILD_ID.into()),
            active_background,
            identity: None,
            model_sources: true,
            executable_replaced: false,
            pushes: false,
        }
    }

    #[test]
    fn drain_poll_waits_while_busy_restarts_when_idle_and_aborts_if_resumed() {
        assert_eq!(
            drain_poll_decision(&info(1, 0, 0, Some(false))),
            DrainPoll::Continue
        );
        assert_eq!(
            drain_poll_decision(&info(0, 2, 0, Some(false))),
            DrainPoll::Continue
        );
        assert_eq!(
            drain_poll_decision(&info(0, 0, 1, Some(false))),
            DrainPoll::Continue
        );
        assert_eq!(
            drain_poll_decision(&info(0, 0, 0, Some(false))),
            DrainPoll::Ready
        );
        assert_eq!(
            drain_poll_decision(&info(0, 0, 0, Some(true))),
            DrainPoll::Aborted
        );
        assert_eq!(
            drain_poll_decision(&info(1, 0, 0, Some(true))),
            DrainPoll::Aborted
        );
    }

    #[test]
    fn drain_unsupported_error_classifies_as_conflict() {
        let err = ControlError::DrainUnsupported { active: 2 };
        assert_eq!(crate::error::classify(&err), Some(ErrorKind::Conflict));
        assert!(err.to_string().contains("2 background task(s)"));
    }

    #[test]
    fn local_restart_refuses_when_client_executable_was_replaced_but_remote_still_proceeds() {
        let replaced = || {
            Err(a206_sandbox::SandboxError::ExecutableReplaced {
                path: PathBuf::from("/opt/agent206 (deleted)"),
            })
        };
        let err = ensure_local_launchable_with(&None, replaced).unwrap_err();
        assert!(matches!(err, ControlError::ClientExecutableReplaced));
        assert_eq!(crate::error::classify(&err), Some(ErrorKind::Unavailable));
        assert!(
            err.to_string().contains("relaunch Agent 206"),
            "error must direct the user to relaunch: {err}"
        );

        // Remote restarts spawn `ssh`, never the local client's executable.
        assert!(
            ensure_local_launchable_with(&Some("ssh://box".into()), replaced).is_ok(),
            "remote restart must not be blocked by local client replacement"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn aborted_deferred_restart_cancels_drain_and_reopens_admission() {
        let dir = tempfile::tempdir().unwrap();
        let gw = crate::gateway::Gateway::open(dir.path()).unwrap();
        let (client, server_task, client_task) = crate::client::tests::duplex_client(&gw);

        // Drain the gateway as `begin_restart_when_idle` does.
        assert_eq!(client.call(Command::Drain).await.unwrap(), Reply::Ok);
        let drained = probe(client.clone()).await.unwrap();
        assert_eq!(drained.accepting_work, Some(false));

        // Simulate the client executable being replaced mid-drain so the
        // deferred restart aborts without stopping the daemon.
        let replaced = ensure_local_launchable_with(&None, || {
            Err(a206_sandbox::SandboxError::ExecutableReplaced {
                path: PathBuf::from("/opt/agent206"),
            })
        })
        .unwrap_err();
        assert!(matches!(replaced, ControlError::ClientExecutableReplaced));

        // Best-effort CancelDrain reopens admission via an attach-only client.
        cancel_drain_on_client(&client).await;
        let reopened = probe(client.clone()).await.unwrap();
        assert_eq!(reopened.accepting_work, Some(true));

        // When the local profile is durably stopped, cancel_drain_best_effort
        // leaves the stop marker intact without attempting to launch a daemon.
        crate::service::mark_stopped(dir.path()).unwrap();
        let shared = Mutex::new(client.clone());
        cancel_drain_best_effort(&shared, dir.path(), &None).await;
        assert!(crate::service::is_stopped(dir.path()));

        drop(shared);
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
}
