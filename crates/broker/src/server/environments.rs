//! Sealed environments (ENV-010 – ENV-024): the main broker keeps each
//! environment's record and key, and starts that environment's own broker
//! with the key on a private pipe. The environment's broker serves its own
//! vault on its own socket, and locks and exits when the pipe closes, so
//! locking the main vault, or the main broker exiting, locks every
//! environment.
//!
//! Messages on the pipe are the same bounded MessagePack frames as the
//! socket's. The environment key crosses it once, in [`ToEnvironment::Open`].
use super::*;
use std::collections::HashMap;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};

/// A file every environment's directory holds, so that an ordinary
/// (unsealed) gateway refuses to start there (ENV-003). It is empty.
pub const ENVIRONMENT_MARKER: &str = "environment";

/// Where an environment's profile lives: named by its id alone (ENV-002),
/// kept short so its sockets fit the platform's path limit.
pub fn environment_root(main_root: &Path, id: uuid::Uuid) -> std::path::PathBuf {
    main_root
        .join("env")
        .join(a206_vault::environment_directory(id))
}

#[derive(Serialize, Deserialize)]
enum ToEnvironment {
    /// The environment key; sent once, first.
    Open { key: WireSecret },
    /// Replace the environment gateway's pairing and return the new one.
    Pair,
    /// Accept `token` once, within [`VOUCH_LIFETIME`], as a user step-up
    /// (ENV-015); it replaces any earlier one.
    Vouch { token: WireSecret },
}

#[derive(Serialize, Deserialize)]
enum FromEnvironment {
    Paired { token: WireSecret },
    Vouched,
    Failed(BrokerError),
}

/// How long a vouched step-up token stays good.
pub(super) const VOUCH_LIFETIME: Duration = Duration::from_secs(60);

/// What the main broker asks of an environment over its pipe.
enum PipeJob {
    Pair(oneshot::Sender<Result<WireSecret, BrokerError>>),
    Vouch(oneshot::Sender<Result<WireSecret, BrokerError>>),
}

use serde::{Deserialize, Serialize};

/// A started environment broker: the pipe to it and, when it is a child
/// process, the process to reap.
pub struct Launched {
    pub to_child: Box<dyn AsyncWrite + Send + Unpin>,
    pub from_child: Box<dyn AsyncRead + Send + Unpin>,
    pub process: Option<tokio::process::Child>,
}

/// How the main broker starts an environment's broker.
pub trait Launcher: Send + Sync + 'static {
    fn launch(&self, root: &Path) -> std::io::Result<Launched>;
}

/// Runs this executable as `agent206 --data-dir <root> vault broker
/// --environment`, with the pipe on its standard input and output.
pub struct ProcessLauncher;

impl Launcher for ProcessLauncher {
    fn launch(&self, root: &Path) -> std::io::Result<Launched> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = root.join("vault");
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(dir.join("broker.log"))?;
        let mut child = tokio::process::Command::new(std::env::current_exe()?)
            .arg("--data-dir")
            .arg(root)
            .args(["vault", "broker", "--environment"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(log)
            .spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::Error::other("the environment broker has no pipe"));
        };
        Ok(Launched {
            to_child: Box::new(stdin),
            from_child: Box::new(stdout),
            process: Some(child),
        })
    }
}

/// Runs the environment's broker as a task of this process. For tests: it
/// shares the process, so it is no isolation boundary.
pub struct InProcessLauncher;

impl Launcher for InProcessLauncher {
    fn launch(&self, root: &Path) -> std::io::Result<Launched> {
        let (to_child, child_in) = tokio::io::duplex(64 * 1024);
        let (child_out, from_child) = tokio::io::duplex(64 * 1024);
        let root = root.to_owned();
        // Detached: it ends when its pipe closes, which the main broker owns.
        tokio::spawn(async move {
            if let Err(error) = serve_environment(&root, child_in, child_out).await {
                let error: &(dyn std::error::Error + 'static) = &error;
                tracing::warn!(error, "an in-process environment broker failed");
            }
        });
        Ok(Launched {
            to_child: Box::new(to_child),
            from_child: Box::new(from_child),
            process: None,
        })
    }
}

/// The environments this main broker has unlocked.
pub(super) struct Environments {
    launcher: Box<dyn Launcher>,
    running: Mutex<HashMap<uuid::Uuid, Running>>,
    serials: std::sync::atomic::AtomicU64,
}

struct Running {
    serial: u64,
    pair: mpsc::Sender<PipeJob>,
    /// The user's last input in one of its windows, or its unlock.
    input: Moment,
    /// Its lock period (ENV-021).
    lock_after: Duration,
}

/// A point in time on both clocks: the monotonic clock does not count
/// time asleep on macOS or Linux, the wall clock does, and either one
/// passing the lock period locks (ENV-021). A wall clock set back only
/// delays nothing the monotonic clock does not also count.
#[derive(Clone, Copy, Debug)]
pub(super) struct Moment {
    mono: Instant,
    wall: std::time::SystemTime,
}

impl Moment {
    pub(super) fn now() -> Self {
        Self {
            mono: Instant::now(),
            wall: std::time::SystemTime::now(),
        }
    }

    /// The longer of the two clocks' readings of the time since `earlier`.
    fn since(self, earlier: Self) -> Duration {
        let mono = self.mono.saturating_duration_since(earlier.mono);
        let wall = self.wall.duration_since(earlier.wall).unwrap_or_default();
        mono.max(wall)
    }

    #[cfg(test)]
    fn later(self, mono: Duration, wall: Duration) -> Self {
        Self {
            mono: self.mono + mono,
            wall: self.wall + wall,
        }
    }
}

/// How often the main broker looks for idle environments.
pub(super) const IDLE_CHECK: Duration = Duration::from_secs(1);

/// The lock period of `minutes` minutes.
pub(super) fn lock_period(minutes: u16) -> Duration {
    Duration::from_secs(u64::from(minutes) * 60)
}

impl Environments {
    pub(super) fn new(launcher: Box<dyn Launcher>) -> Self {
        Self {
            launcher,
            running: Mutex::default(),
            serials: Default::default(),
        }
    }

    fn running(&self) -> MutexGuard<'_, HashMap<uuid::Uuid, Running>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn is_unlocked(&self, id: uuid::Uuid) -> bool {
        self.running()
            .get(&id)
            .is_some_and(|running| !running.pair.is_closed())
    }

    /// Close one environment's pipe: its broker locks and exits (ENV-024).
    pub(super) fn lock(&self, id: uuid::Uuid) {
        self.running().remove(&id);
    }

    /// Close every environment's pipe (ENV-024).
    pub(super) fn lock_all(&self) {
        self.running().clear();
    }

    pub(super) fn any(&self) -> bool {
        !self.running().is_empty()
    }

    /// Restart `id`'s lock period at `now`; `false` when it is locked.
    pub(super) fn input(&self, id: uuid::Uuid, now: Moment) -> bool {
        match self.running().get_mut(&id) {
            Some(running) if !running.pair.is_closed() => {
                running.input = now;
                true
            }
            _ => false,
        }
    }

    /// A changed lock period applies at once, from the last input.
    pub(super) fn set_lock_period(&self, id: uuid::Uuid, lock_after: Duration) {
        if let Some(running) = self.running().get_mut(&id) {
            running.lock_after = lock_after;
        }
    }

    /// How long until `id` locks without input; `None` when locked.
    pub(super) fn locks_in(&self, id: uuid::Uuid, now: Moment) -> Option<Duration> {
        self.running()
            .get(&id)
            .filter(|running| !running.pair.is_closed())
            .map(|running| running.lock_after.saturating_sub(now.since(running.input)))
    }

    /// Lock every environment whose lock period has passed by `now`
    /// (ENV-021); returns how many locked.
    pub(super) fn lock_idle(&self, now: Moment) -> usize {
        let mut running = self.running();
        let before = running.len();
        running.retain(|_, r| now.since(r.input) < r.lock_after);
        before - running.len()
    }
}

/// Lock idle environments until the broker ends (ENV-021).
pub(super) async fn lock_idle(shared: std::sync::Weak<Shared>) {
    let mut ticks = tokio::time::interval(IDLE_CHECK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let locked = shared.environments.lock_idle(Moment::now());
        if locked > 0 {
            tracing::info!(locked, "locked idle environments");
        }
    }
}

/// What the connection does, off the blocking handler, to unlock one.
pub(super) struct Unlock {
    pub(super) id: uuid::Uuid,
    pub(super) root: std::path::PathBuf,
    /// Taken under the vault lock; `None` when the environment is already
    /// running and only needs a new pairing.
    pub(super) key: Option<Secret>,
    /// Its lock period (ENV-021).
    pub(super) lock_after: Duration,
    /// The main vault's generation when the unlock was allowed: a lock
    /// meanwhile voids it (ENV-024).
    pub(super) generation: u64,
}

/// Unlock `job.id`: start its broker with the key, or ask the running one
/// for a new pairing (ENV-012, ENV-020).
pub(super) async fn unlock(shared: &Arc<Shared>, mut job: Unlock) -> Result<Reply, BrokerError> {
    let environments = &shared.environments;
    let pair = match job.key.take() {
        None => environments
            .running()
            .get(&job.id)
            .map(|running| running.pair.clone()),
        Some(key) => Some(start(shared, &job, key).await?),
    };
    let pair = pair.ok_or(BrokerError::Environment(EnvironmentFailure::Start))?;
    let token = ask(&pair, PipeJob::Pair, EnvironmentFailure::Start).await?;
    Ok(Reply::EnvironmentPairing { token })
}

/// A one-use step-up token for the unlocked environment `id`'s own broker
/// (ENV-015).
pub(super) async fn vouch(shared: &Arc<Shared>, id: uuid::Uuid) -> Result<Reply, BrokerError> {
    let pipe = shared
        .environments
        .running()
        .get(&id)
        .map(|running| running.pair.clone())
        .ok_or(BrokerError::Environment(EnvironmentFailure::Locked))?;
    let token = ask(&pipe, PipeJob::Vouch, EnvironmentFailure::Locked).await?;
    Ok(Reply::EnvironmentVouch { token })
}

/// Ask the task that owns an environment's pipe; a closed pipe is `gone`.
async fn ask(
    pipe: &mpsc::Sender<PipeJob>,
    job: fn(oneshot::Sender<Result<WireSecret, BrokerError>>) -> PipeJob,
    gone: EnvironmentFailure,
) -> Result<WireSecret, BrokerError> {
    let (answer, answered) = oneshot::channel();
    pipe.send(job(answer))
        .await
        .map_err(|_| BrokerError::Environment(gone))?;
    answered.await.map_err(|_| BrokerError::Environment(gone))?
}

/// Start the environment's broker and open its vault; the task that owns
/// its pipe answers pairing requests until the pipe is dropped.
async fn start(
    shared: &Arc<Shared>,
    job: &Unlock,
    key: Secret,
) -> Result<mpsc::Sender<PipeJob>, BrokerError> {
    let (id, root) = (job.id, job.root.as_path());
    let start_failed = |error: std::io::Error| {
        let error: &(dyn std::error::Error + 'static) = &error;
        tracing::warn!(error, "could not start an environment broker");
        BrokerError::Environment(EnvironmentFailure::Start)
    };
    let mut launched = shared
        .environments
        .launcher
        .launch(root)
        .map_err(start_failed)?;
    let open = key.expose(|key| {
        a206_protocol::encode(&ToEnvironment::Open {
            key: WireSecret::new(key.to_owned()),
        })
    });
    drop(key);
    let open = open
        .map(Zeroizing::new)
        .map_err(std::io::Error::other)
        .map_err(start_failed)?;
    launched
        .to_child
        .write_all(&open)
        .await
        .map_err(start_failed)?;
    let mut from_child = Frames::new(launched.from_child);
    match tokio::time::timeout(Duration::from_secs(30), from_child.next()).await {
        Ok(Ok(Some(FromEnvironment::Paired { token }))) => {
            let (pair, requests) = mpsc::channel(4);
            let serial = shared
                .environments
                .serials
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // A pairing asked for now is answered with the one the
            // environment minted as it opened.
            let first = Some(token);
            // Owns the pipe; detached, it ends when the pipe is dropped
            // (lock) or the environment's broker exits.
            tokio::spawn(own_pipe(
                Arc::downgrade(shared),
                id,
                serial,
                launched.to_child,
                from_child,
                launched.process,
                requests,
                first,
            ));
            // Registered under the main vault's lock, and only if it has not
            // locked since the unlock was allowed: a lock that came while
            // the environment started either is seen here, or runs its
            // cascade after this and finds it. Refused, the pair sender is
            // dropped, which closes the pipe and locks the environment.
            let vault = shared.vault();
            if vault.is_locked() || vault.generation() != job.generation {
                return Err(BrokerError::Locked);
            }
            shared.environments.running().insert(
                id,
                Running {
                    serial,
                    pair: pair.clone(),
                    input: Moment::now(),
                    lock_after: job.lock_after,
                },
            );
            drop(vault);
            Ok(pair)
        }
        Ok(Ok(Some(FromEnvironment::Failed(error)))) => Err(error),
        Ok(Ok(None | Some(FromEnvironment::Vouched))) | Ok(Err(_)) | Err(_) => {
            if let Some(mut process) = launched.process {
                // It failed to answer; it holds no key we gave it beyond
                // its own memory, which ends with it.
                process.start_kill().ignore();
            }
            Err(BrokerError::Environment(EnvironmentFailure::Start))
        }
    }
}

use a206_core::Ignore;

#[allow(clippy::too_many_arguments)]
async fn own_pipe(
    shared: std::sync::Weak<Shared>,
    id: uuid::Uuid,
    serial: u64,
    mut to_child: Box<dyn AsyncWrite + Send + Unpin>,
    mut from_child: Frames<FromEnvironment>,
    process: Option<tokio::process::Child>,
    mut requests: mpsc::Receiver<PipeJob>,
    mut first: Option<WireSecret>,
) {
    loop {
        let job = tokio::select! {
            request = requests.recv() => match request {
                Some(job) => job,
                None => break,
            },
            // The environment's broker exited or wrote out of turn.
            _ = from_child.next() => break,
        };
        let (message, answer, vouched) = match job {
            PipeJob::Pair(answer) => {
                if let Some(token) = first.take() {
                    answer.send(Ok(token)).ignore();
                    continue;
                }
                (ToEnvironment::Pair, answer, None)
            }
            PipeJob::Vouch(answer) => {
                let token = random_token();
                (
                    ToEnvironment::Vouch {
                        token: WireSecret::new(token.expose().to_owned()),
                    },
                    answer,
                    Some(token),
                )
            }
        };
        let Ok(frame) = a206_protocol::encode(&message).map(Zeroizing::new) else {
            break;
        };
        drop(message);
        if to_child.write_all(&frame).await.is_err() {
            break;
        }
        match (from_child.next().await, vouched) {
            (Ok(Some(FromEnvironment::Paired { token })), None) => answer.send(Ok(token)).ignore(),
            (Ok(Some(FromEnvironment::Vouched)), Some(token)) => answer.send(Ok(token)).ignore(),
            (Ok(Some(FromEnvironment::Failed(error))), _) => answer.send(Err(error)).ignore(),
            _ => break,
        }
    }
    // Closing the pipe locks the environment.
    drop(to_child);
    drop(from_child);
    if let Some(shared) = shared.upgrade() {
        let mut running = shared.environments.running();
        if running.get(&id).is_some_and(|r| r.serial == serial) {
            running.remove(&id);
        }
    }
    if let Some(mut process) = process {
        // Give it time to lock and exit; a broker that hangs is ended.
        if tokio::time::timeout(Duration::from_secs(10), process.wait())
            .await
            .is_err()
        {
            process.start_kill().ignore();
            process.wait().await.ignore();
        }
    }
}

/// Bounded MessagePack frames read from a pipe.
struct Frames<T> {
    reader: Box<dyn AsyncRead + Send + Unpin>,
    decoder: Decoder,
    queue: VecDeque<T>,
    bytes: Vec<u8>,
}

impl<T: serde::de::DeserializeOwned> Frames<T> {
    fn new(reader: Box<dyn AsyncRead + Send + Unpin>) -> Self {
        Self {
            reader,
            decoder: Decoder::default(),
            queue: VecDeque::new(),
            bytes: vec![0; 8192],
        }
    }

    /// The next frame; `None` at the end of the pipe. Cancel-safe: a frame
    /// read in part stays in the decoder.
    async fn next(&mut self) -> std::io::Result<Option<T>> {
        loop {
            if let Some(frame) = self.queue.pop_front() {
                return Ok(Some(frame));
            }
            let count = self.reader.read(&mut self.bytes).await?;
            if count == 0 {
                self.decoder.finish().map_err(std::io::Error::other)?;
                return Ok(None);
            }
            let frames: Vec<T> = self
                .decoder
                .feed(self.bytes.get(..count).unwrap_or_default())
                .map_err(std::io::Error::other)?;
            self.queue.extend(frames);
        }
    }
}

async fn tell(
    to_parent: &mut (impl AsyncWrite + Unpin),
    message: &FromEnvironment,
) -> std::io::Result<()> {
    let frame = a206_protocol::encode(message).map_err(std::io::Error::other)?;
    to_parent.write_all(&frame).await?;
    to_parent.flush().await
}

/// Serve an environment's own broker (ENV-001, ENV-012): wait for its key
/// on `from_parent`, open (or create) its vault and store key, answer with
/// its gateway's pairing, then serve its socket until `from_parent` closes,
/// which locks the vault and ends it.
pub async fn serve_environment(
    root: &Path,
    from_parent: impl AsyncRead + Send + Unpin + 'static,
    mut to_parent: impl AsyncWrite + Send + Unpin + 'static,
) -> std::io::Result<()> {
    let mut parent = Frames::<ToEnvironment>::new(Box::new(from_parent));
    let Some(ToEnvironment::Open { key }) = parent.next().await? else {
        return Err(std::io::Error::other(
            "the main broker did not send the environment's key first",
        ));
    };
    let marked = std::fs::create_dir_all(root).and_then(|()| {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(root.join(ENVIRONMENT_MARKER))
            .map(drop)
    });
    let (lock, listener, shared) = match marked.and_then(|()| super::bind(root, true)) {
        Ok(bound) => bound,
        Err(error) => {
            tell(
                &mut to_parent,
                &FromEnvironment::Failed(BrokerError::Environment(EnvironmentFailure::Start)),
            )
            .await
            .ignore();
            return Err(error);
        }
    };
    let opened = {
        let mut vault = shared.vault();
        let key = Secret::new(key.expose().to_owned());
        vault
            .unlock(&key)
            .and_then(|()| vault.store_key().map(drop))
            .map(|()| mint_pairing(&shared, vault.generation()))
    };
    drop(key);
    let token = match opened {
        Ok(token) => token,
        Err(error) => {
            shared.vault().lock();
            {
                let error: &(dyn std::error::Error + 'static) = &error;
                tracing::warn!(error, "could not open the environment's vault");
            }
            tell(
                &mut to_parent,
                &FromEnvironment::Failed(BrokerError::Environment(EnvironmentFailure::Open)),
            )
            .await
            .ignore();
            return Ok(());
        }
    };
    tell(&mut to_parent, &FromEnvironment::Paired { token }).await?;
    let (asked, mut asks) = mpsc::channel::<ToEnvironment>(4);
    // Reads the pipe; detached, it ends with the pipe. Its end stops the
    // broker: the main broker locked this environment or went away.
    let watcher = shared.clone();
    tokio::spawn(async move {
        while let Ok(Some(ask @ (ToEnvironment::Pair | ToEnvironment::Vouch { .. }))) =
            parent.next().await
        {
            if asked.send(ask).await.is_err() {
                break;
            }
        }
        watcher.vault().lock();
        watcher.stop.cancel();
    });
    let paired = shared.clone();
    let answering = tokio::spawn(async move {
        while let Some(ask) = asks.recv().await {
            let message = {
                let vault = paired.vault();
                if vault.is_locked() {
                    FromEnvironment::Failed(BrokerError::Locked)
                } else if let ToEnvironment::Vouch { token } = ask {
                    *paired.vouch.lock().unwrap_or_else(|e| e.into_inner()) = Some((
                        Zeroizing::new(token.expose().to_owned()),
                        Instant::now() + VOUCH_LIFETIME,
                    ));
                    FromEnvironment::Vouched
                } else {
                    FromEnvironment::Paired {
                        token: mint_pairing(&paired, vault.generation()),
                    }
                }
            };
            if tell(&mut to_parent, &message).await.is_err() {
                break;
            }
        }
    });
    let served = super::accept(&shared, listener, root, lock).await;
    shared.vault().lock();
    answering.abort();
    served
}

#[cfg(test)]
mod idle_tests {
    use super::*;

    fn running(
        environments: &Environments,
        id: uuid::Uuid,
        input: Moment,
        minutes: u16,
    ) -> mpsc::Receiver<PipeJob> {
        let (pair, requests) = mpsc::channel(1);
        environments.running().insert(
            id,
            Running {
                serial: 0,
                pair,
                input,
                lock_after: lock_period(minutes),
            },
        );
        requests
    }

    /// ENV-021: an environment locks once its period passes without input,
    /// on either clock, and input restarts the period.
    #[test]
    fn idle_environments_lock_on_either_clock() {
        let environments = Environments::new(Box::new(InProcessLauncher));
        let start = Moment::now();
        let (a, b, c) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let _a = running(&environments, a, start, 1);
        let _b = running(&environments, b, start, 10);
        let _c = running(&environments, c, start, 10);
        let minute = Duration::from_secs(60);
        let second = Duration::from_secs(1);

        // Input on b just before its minute would have passed, were it 1.
        let almost = start.later(minute - second, minute - second);
        assert!(environments.input(b, almost));
        assert_eq!(environments.lock_idle(almost), 0);
        assert_eq!(environments.locks_in(a, almost), Some(second));

        // A minute passes on the monotonic clock only: a locks.
        let later = start.later(minute, Duration::ZERO);
        assert_eq!(environments.lock_idle(later), 1);
        assert!(!environments.is_unlocked(a));
        assert!(!environments.input(a, later));
        assert_eq!(environments.locks_in(a, later), None);

        // Ten minutes asleep: the monotonic clock stood still, the wall
        // clock did not. c locks; b, touched at 0:59, has 59 seconds left.
        let woke = start.later(minute, 10 * minute);
        assert_eq!(environments.lock_idle(woke), 1);
        assert!(!environments.is_unlocked(c));
        assert!(environments.is_unlocked(b));
        assert_eq!(environments.locks_in(b, woke), Some(minute - second));

        // A shorter period applies at once.
        environments.set_lock_period(b, lock_period(1));
        assert_eq!(environments.lock_idle(woke), 1);
        assert!(!environments.any());
    }

    /// A wall clock set back never shortens the period.
    #[test]
    fn a_clock_set_back_counts_nothing() {
        let environments = Environments::new(Box::new(InProcessLauncher));
        let start = Moment::now();
        let id = uuid::Uuid::new_v4();
        let _id = running(&environments, id, start, 1);
        let back = Moment {
            mono: start.mono + Duration::from_secs(5),
            wall: start.wall - Duration::from_secs(3600),
        };
        assert_eq!(environments.lock_idle(back), 0);
        assert_eq!(
            environments.locks_in(id, back),
            Some(Duration::from_secs(55))
        );
    }
}
