//! The connection to the gateway: which one this window talks to, the latest
//! snapshot it reported, and the commands the window sends it.
//!
//! Gateway I/O runs on a Tokio runtime of its own; gpui's executor awaits the
//! answers through one-shot channels, so the window never blocks on the
//! network.
use crate::environments::Seal;
use crate::gateways::{Known, Profile, place};
use crate::vault::{Broker, Place as VaultPlace};
use a206_core::{
    AgentProfiles, AgentTeams, Agents, Command, ErrorKind, ErrorReport, GatewayAction,
    GatewayPhase, GatewayReport, GatewayTarget, Id, Reply, Settings, Snapshot,
};
use a206_runtime::control::GatewayController;
use gpui_kit::{App, AppContext, Context, Entity, Global, SharedString, Task, Window};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Tracks a desktop-owned ACP agent sign-in session so closing the dialog,
/// closing the main window, or quitting the app cancels it cleanly without
/// disturbing sessions owned by another client.
#[derive(Default)]
pub struct OwnedLogin {
    pub closed: bool,
    pub session: Option<Id>,
    pub pending_start: Option<tokio::sync::oneshot::Receiver<Option<Id>>>,
}

/// App-scoped registry of desktop-owned ACP sign-in sessions, kept independent
/// of window and `Gateway` entity lifetimes so closing the last window before
/// app shutdown still cancels every owned session.
#[derive(Default)]
struct OwnedLoginRegistry {
    entries: Vec<(Line, Arc<Mutex<OwnedLogin>>)>,
}

impl Global for OwnedLoginRegistry {}

/// Register a desktop-owned ACP agent sign-in session in the app-scoped quit
/// registry so closing the main window or quitting the app cancels it and waits
/// for delivery even after window-owned entities drop.
pub fn track_owned_login(line: Line, owned: Arc<Mutex<OwnedLogin>>, cx: &mut App) {
    if !cx.has_global::<OwnedLoginRegistry>() {
        cx.set_global(OwnedLoginRegistry::default());
        cx.on_app_quit(|cx| {
            let entries = if cx.has_global::<OwnedLoginRegistry>() {
                std::mem::take(&mut cx.global_mut::<OwnedLoginRegistry>().entries)
            } else {
                Vec::new()
            };
            async move {
                for (line, entry) in entries {
                    let (session, pending) = {
                        let Ok(mut guard) = entry.lock() else {
                            continue;
                        };
                        guard.closed = true;
                        (guard.session.take(), guard.pending_start.take())
                    };
                    let target = match session {
                        Some(id) => Some(id),
                        None => match pending {
                            Some(rx) => rx.await.ok().flatten(),
                            None => None,
                        },
                    };
                    if let Some(session) = target
                        && let Err(error) = line.ask(Command::CancelBackendLogin { session }).await
                    {
                        tracing::debug!(
                            %session,
                            %error,
                            "could not cancel agent sign-in on app quit"
                        );
                    }
                }
            }
        })
        .detach();
    }
    let registry = cx.global_mut::<OwnedLoginRegistry>();
    registry.entries.retain(|(_, entry)| {
        entry
            .lock()
            .map(|g| !(g.closed && g.session.is_none() && g.pending_start.is_none()))
            .unwrap_or(false)
    });
    registry.entries.push((line, owned));
}

/// How often the window asks the gateway for its state.
const POLL: Duration = Duration::from_secs(2);
/// While a reply streams, a shorter wait keeps the text moving.
const POLL_STREAMING: Duration = Duration::from_millis(400);

/// Where this window's gateway is, from the command line and the profile.
#[derive(Debug, Clone)]
pub struct Target {
    /// The profile's data folder.
    pub root: PathBuf,
    /// An SSH endpoint named with `--remote`.
    pub remote: Option<String>,
    /// The profile's gateway named with `--gateway`.
    pub gateway: Option<String>,
}

/// How the window stands with its gateway.
#[derive(Debug, Clone, PartialEq)]
pub enum Link {
    /// No gateway is set up yet, or its saved setup could not be read.
    NotSetUp(Option<ErrorReport>),
    /// Waiting on the first answer.
    Connecting,
    /// The gateway answered and is running.
    Connected,
    /// The gateway is stopped on purpose.
    Stopped,
    /// The gateway could not be reached.
    Offline(Option<ErrorReport>),
}

impl Link {
    /// The short label the status badge shows.
    pub fn label(&self) -> &'static str {
        match self {
            Self::NotSetUp(_) => "Not set up",
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Stopped => "Stopped",
            Self::Offline(_) => "Offline",
        }
    }
}

/// A failed command, kept for the error banner until dismissed.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    /// What the window was doing, in words.
    pub doing: String,
    pub report: ErrorReport,
}

/// Answers a preview or a test gives in the gateway's place; `None` fails the
/// command as if no gateway were reachable.
#[cfg(any(test, feature = "preview"))]
pub type Answers = Rc<dyn Fn(&Command) -> Option<Reply>>;

/// The window's gateway connection and the state it last reported.
pub struct Gateway {
    controller: Option<GatewayController>,
    /// The profile this window was opened on.
    pub profile: Option<Profile>,
    /// The gateways the profile names. Empty in a window on an endpoint named
    /// on the command line, which is none of them.
    pub known: Vec<Known>,
    /// The gateway's name in the profile, when it has one.
    pub name: Option<String>,
    /// Where the gateway runs; none before one is set up.
    pub target: Option<GatewayTarget>,
    /// Whether it runs on this computer, so its folders are the ones the
    /// system's own pickers show.
    pub local: bool,
    /// Local Agent 206 state directory on this computer, kept protected when
    /// reading desktop-picked attachments for a remote SSH gateway.
    pub local_root: Option<PathBuf>,
    /// Where its vault is.
    pub vault: VaultPlace,
    /// The sealed environment whose gateway it is.
    pub seal: Option<Seal>,
    pub link: Link,
    pub report: Option<GatewayReport>,
    pub snapshot: Rc<Snapshot>,
    /// Whether a first snapshot arrived since connecting.
    pub loaded: bool,
    /// A lifecycle action in progress.
    pub busy: Option<GatewayAction>,
    pub failure: Option<Failure>,
    /// Which connection the running polls belong to.
    generation: u64,
    /// How many times the state was asked for, and the newest answer shown:
    /// answers can arrive out of order, and an older one changes nothing.
    asked: u64,
    shown: u64,
    /// Settings saves on their way, and the first ask whose answer can hold
    /// all the finished ones. Until then the window keeps what it saved, so a
    /// choice does not flicker back.
    saving: usize,
    pub(crate) settings_from: u64,
    /// The commands a test's window sent, but not what its pages read.
    #[cfg(test)]
    pub sent: Vec<Command>,
    #[cfg(any(test, feature = "preview"))]
    pub answers: Option<Answers>,
    _poll: Option<Task<()>>,
}

/// The Tokio runtime gateway I/O runs on.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("a206-desktop-io")
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            // Without a runtime the window cannot talk to any gateway; there
            // is nothing to show it in yet, so the process ends with the cause.
            Err(error) => {
                tracing::error!(%error, "could not start the gateway I/O runtime");
                std::process::exit(1)
            }
        }
    })
}

/// Run `future` on the I/O runtime and wait for it from any executor.
pub async fn on_io<T: Send + 'static>(
    future: impl std::future::Future<Output = T> + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    runtime().spawn(async move {
        // The window stopped waiting; nobody is left to tell.
        sender.send(future.await).ok();
    });
    receiver.await.ok()
}

fn lost() -> ErrorReport {
    ErrorReport::new(ErrorKind::Internal, "the gateway connection stopped")
}

/// What a page asks the gateway through, one command after another.
#[derive(Clone)]
pub struct Line {
    controller: Option<GatewayController>,
    #[cfg(any(test, feature = "preview"))]
    answers: Option<Answers>,
}

impl Line {
    /// Send `command` and wait for its answer.
    pub async fn ask(&self, command: Command) -> Result<Reply, ErrorReport> {
        #[cfg(any(test, feature = "preview"))]
        if let Some(reply) = self.answers.as_ref().and_then(|answer| answer(&command)) {
            return reply.into_result();
        }
        let Some(controller) = self.controller.clone() else {
            return Err(ErrorReport::new(
                ErrorKind::Unavailable,
                "no gateway is set up",
            ));
        };
        on_io(async move {
            controller
                .call(command)
                .await
                .map_err(|error| a206_runtime::error::report(&error))
        })
        .await
        .unwrap_or_else(|| Err(lost()))
        .and_then(Reply::into_result)
    }
}

impl Gateway {
    /// Connect to the gateway `target` names: an explicit `--remote`, the
    /// profile's gateway named with `--gateway`, or the profile's default.
    /// Without a saved setup the window opens setup.
    pub fn new(target: Target, cx: &mut Context<Self>) -> Self {
        use a206_runtime::connection;
        let Target {
            root,
            remote,
            gateway: named,
        } = target;
        let mut gateway = Self {
            profile: Some(Profile::Real(root.clone())),
            local_root: Some(root.clone()),
            link: Link::Connecting,
            ..Self::showing(Snapshot::default())
        };
        if remote.is_none() {
            // What cannot be read is told by `resolve` below.
            gateway.known = Profile::Real(root.clone()).gateways().unwrap_or_default();
            let default = gateway.known.iter().find(|known| known.default);
            gateway.name = named.clone().or_else(|| default.map(|k| k.name.clone()));
        }
        let selection = connection::Selection {
            remote,
            gateway: named,
        };
        match connection::resolve(&root, selection) {
            Ok(Some(resolved)) => {
                gateway.vault = match &resolved {
                    GatewayTarget::Local => VaultPlace::Here(Broker::open(root.clone())),
                    GatewayTarget::Ssh { .. } => VaultPlace::There,
                };
                let remote = resolved.remote().map(str::to_owned);
                gateway.local = resolved == GatewayTarget::Local;
                gateway.target = Some(resolved);
                // The controller starts its own thread and runtime.
                gateway.controller = Some(GatewayController::new(root, remote));
                gateway.start_polling(cx);
            }
            Ok(None) => gateway.link = Link::NotSetUp(None),
            Err(error) => {
                gateway.link = Link::NotSetUp(Some(a206_runtime::error::report(&error)));
            }
        }
        gateway
    }

    /// The gateway of the unlocked environment `seal` of the profile at
    /// `main_root`. This window never starts it: only an unlock does.
    pub fn sealed(seal: Seal, main_root: &Path, cx: &mut Context<Self>) -> Self {
        let root = a206_runtime::environments::root(main_root, seal.id);
        let broker = seal.main.read(cx).broker();
        let broker = broker.and_then(|main| main.sealed(seal.id));
        let mut gateway = Self {
            controller: Some(GatewayController::attach(root.clone(), None)),
            local: true,
            local_root: Some(root),
            target: Some(GatewayTarget::Local),
            vault: broker.map_or(VaultPlace::Nowhere, VaultPlace::Here),
            seal: Some(seal),
            link: Link::Connecting,
            ..Self::showing(Snapshot::default())
        };
        gateway.start_polling(cx);
        gateway
    }

    /// A stand-in where a window has the vault `broker` alone.
    pub fn none(broker: Broker) -> Self {
        Self {
            vault: VaultPlace::Here(broker),
            ..Self::showing(Snapshot::default())
        }
    }

    /// Whether it is a sealed environment's.
    pub fn is_sealed(&self) -> bool {
        self.seal.is_some()
    }

    /// Where it runs, in words.
    pub fn place(&self) -> String {
        self.target.as_ref().map(place).unwrap_or_default()
    }

    /// Read again which gateways the profile names, after a change to it.
    pub fn read_profile(&mut self, cx: &mut Context<Self>) {
        // A window on an endpoint of its own has none to switch to.
        if self.name.is_none() && self.target.is_some() {
            return;
        }
        let Some(profile) = &self.profile else {
            return;
        };
        match profile.gateways() {
            Ok(known) => self.known = known,
            Err(report) => {
                self.failure = Some(Failure {
                    doing: "Reading the list of gateways".to_owned(),
                    report,
                });
            }
        }
        cx.notify();
    }

    /// The names of the profile's gateways this window does not show.
    pub fn others(&self) -> Vec<String> {
        self.known
            .iter()
            .filter(|known| self.name.as_ref() != Some(&known.name))
            .map(|known| known.name.clone())
            .collect()
    }

    /// Its name, when the profile has others to tell it from.
    pub fn label(&self) -> Option<&str> {
        let name = self.name.as_deref()?;
        (self.known.len() > 1).then_some(name)
    }

    /// Whether this window can turn to another gateway now, or why not.
    pub fn may_leave(&self) -> Result<(), ErrorReport> {
        let waits = self.report.as_ref().is_some_and(|r| r.pending_restart);
        let why = if self.busy.is_some() {
            "wait for what the gateway is doing"
        } else if waits {
            // This window restarts it once it is idle; without the window it
            // would go on refusing new work.
            "the gateway waits to restart when idle; cancel that or wait for it"
        } else {
            return Ok(());
        };
        Err(ErrorReport::new(ErrorKind::Conflict, why))
    }

    /// A window shown with `snapshot` in place of a gateway, for previews
    /// and screenshots: `answers` stand in for it, and every other command
    /// fails as if none were reachable.
    #[cfg(any(test, feature = "preview"))]
    pub fn preloaded(snapshot: Snapshot, answers: Answers) -> Self {
        Self {
            answers: Some(answers),
            name: Some("preview".to_owned()),
            target: Some(GatewayTarget::Local),
            link: Link::Connected,
            loaded: true,
            ..Self::showing(snapshot)
        }
    }

    /// A gateway nothing is connected to, showing `snapshot`.
    fn showing(snapshot: Snapshot) -> Self {
        Self {
            controller: None,
            profile: None,
            known: Vec::new(),
            name: None,
            target: None,
            local: false,
            local_root: None,
            vault: VaultPlace::Nowhere,
            seal: None,
            link: Link::NotSetUp(None),
            report: None,
            snapshot: Rc::new(snapshot),
            loaded: false,
            busy: None,
            failure: None,
            generation: 0,
            asked: 0,
            shown: 0,
            saving: 0,
            settings_from: 0,
            #[cfg(test)]
            sent: vec![],
            #[cfg(any(test, feature = "preview"))]
            answers: None,
            _poll: None,
        }
    }

    /// The gateway takes commands that create work.
    pub fn ready(&self) -> bool {
        self.link == Link::Connected && self.busy.is_none()
    }

    pub fn settings(&self) -> &Settings {
        &self.snapshot.settings
    }

    /// The first ask whose answer holds everything changed so far.
    pub fn next_answer(&self) -> u64 {
        self.asked + 1
    }

    /// Whether the answer to `ask` is shown. A window that never asks has
    /// nothing to wait for.
    pub fn answered(&self, ask: u64) -> bool {
        self.shown >= ask || self.controller.is_none()
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(controller) = this.update(cx, |this, _| this.controller.clone()) else {
                    return;
                };
                let Some(controller) = controller else { return };
                let streaming = poll_once(&this, cx, controller, generation).await;
                let wait = if streaming { POLL_STREAMING } else { POLL };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    /// Ask for the state again now, after an action changed it.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(controller) = self.controller.clone() else {
            return;
        };
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            poll_once(&this, cx, controller, generation).await;
        })
        .detach();
    }

    /// A line to the gateway that outlives this borrow.
    pub fn line(&self) -> Line {
        Line {
            controller: self.controller.clone(),
            #[cfg(any(test, feature = "preview"))]
            answers: self.answers.clone(),
        }
    }

    /// Send `command` and wait for its answer.
    fn exchange(
        &self,
        command: Command,
    ) -> impl Future<Output = Result<Reply, ErrorReport>> + 'static {
        let line = self.line();
        async move { line.ask(command).await }
    }

    /// Send `command`; `done` gets the answer on the UI thread. A failure is
    /// also kept for the error banner, labelled with `doing`.
    pub fn call(
        &mut self,
        doing: impl Into<String>,
        command: Command,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Reply, ErrorReport>, &mut Context<Self>) + 'static,
    ) {
        let doing = doing.into();
        #[cfg(test)]
        self.sent.push(command.clone());
        let answer = self.exchange(command);
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                if this
                    .failure
                    .as_ref()
                    .is_some_and(|last| last.doing == doing)
                {
                    // The same action went through, or failed anew.
                    this.failure = None;
                }
                if let Err(report) = &result {
                    tracing::warn!(doing = %doing, error = %report, "gateway command failed");
                    this.failure = Some(Failure {
                        doing: doing.clone(),
                        report: report.clone(),
                    });
                }
                done(this, result, cx);
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// [`Self::call`] when only a failure matters.
    pub fn send(&mut self, doing: impl Into<String>, command: Command, cx: &mut Context<Self>) {
        self.call(doing, command, cx, |_, _, _| {});
    }

    /// Save the gateway's settings with `change` applied to the latest ones.
    /// Nothing is saved before the gateway sent its own: a save replaces all
    /// of them.
    pub fn save_settings(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        if !self.loaded {
            self.failure = Some(Failure {
                doing: "Saving settings".to_owned(),
                report: ErrorReport::new(
                    ErrorKind::Unavailable,
                    "the gateway has not sent its settings yet",
                ),
            });
            cx.notify();
            return;
        }
        let mut settings = self.snapshot.settings.clone();
        change(&mut settings);
        // Shown at once; a snapshot asked for after the save confirms it, or
        // takes it back when the gateway refused.
        Rc::make_mut(&mut self.snapshot).settings = settings.clone();
        self.saving += 1;
        self.call(
            "Saving settings",
            Command::SaveSettings(Box::new(settings)),
            cx,
            |this, _, _| {
                this.saving -= 1;
                this.settings_from = this.next_answer();
            },
        );
        cx.notify();
    }

    /// Show `snapshot`, the answer to ask number `asked`. Returns whether it
    /// changed anything.
    pub(crate) fn take_snapshot(&mut self, asked: u64, mut snapshot: Snapshot) -> bool {
        if asked < self.shown {
            return false;
        }
        self.shown = asked;
        if self.saving > 0 || asked < self.settings_from {
            snapshot.settings = self.snapshot.settings.clone();
        }
        let changed = !self.loaded || *self.snapshot != snapshot;
        self.loaded = true;
        if changed {
            self.snapshot = Rc::new(snapshot);
        }
        changed
    }

    /// Start, stop or restart the gateway.
    pub fn control(&mut self, action: GatewayAction, cx: &mut Context<Self>) {
        let Some(controller) = self.controller.clone() else {
            return;
        };
        self.busy = Some(action);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = on_io(async move {
                controller
                    .control(action)
                    .await
                    .map_err(|error| a206_runtime::error::report(&error))
            })
            .await
            .unwrap_or_else(|| Err(lost()));
            this.update(cx, |this, cx| {
                this.busy = None;
                // The report says how the gateway stands even when the action
                // failed, and carries why.
                let failure = match result {
                    Ok(report) => {
                        let failure = report.failure_report();
                        this.take_report(report);
                        failure
                    }
                    Err(report) => Some(report),
                };
                this.failure = failure.map(|report| Failure {
                    doing: action_doing(action).to_owned(),
                    report,
                });
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn take_report(&mut self, report: GatewayReport) {
        // A restart that waited for work to finish and then failed is told
        // only by the reports after it, from a gateway that still runs.
        let failed = report.failure_report();
        if report.phase == GatewayPhase::Running
            && failed != self.report.as_ref().and_then(|last| last.failure_report())
            && let Some(report) = failed
        {
            self.failure = Some(Failure {
                doing: action_doing(GatewayAction::Restart).to_owned(),
                report,
            });
        }
        self.link = match report.phase {
            GatewayPhase::Running => Link::Connected,
            GatewayPhase::Stopped => Link::Stopped,
            GatewayPhase::Offline => Link::Offline(report.failure_report()),
        };
        if self.report.as_ref() != Some(&report) {
            self.report = Some(report);
        }
    }
}

fn action_doing(action: GatewayAction) -> &'static str {
    match action {
        GatewayAction::Status => "Checking the gateway",
        GatewayAction::Start => "Starting the gateway",
        GatewayAction::Stop => "Stopping the gateway",
        GatewayAction::Restart | GatewayAction::RestartWhenIdle => "Restarting the gateway",
        GatewayAction::CancelRestart => "Cancelling the restart",
        GatewayAction::Reconnect => "Reconnecting",
    }
}

/// One poll: the gateway's status, then its snapshot while it runs. Returns
/// whether a reply is streaming, so the next poll comes sooner.
async fn poll_once(
    this: &gpui_kit::WeakEntity<Gateway>,
    cx: &mut gpui_kit::AsyncApp,
    controller: GatewayController,
    generation: u64,
) -> bool {
    let busy = this
        .update(cx, |this, _| {
            this.busy.is_some() || this.generation != generation
        })
        .unwrap_or(true);
    if busy {
        return false;
    }
    let status = {
        let controller = controller.clone();
        on_io(async move {
            controller
                .control(GatewayAction::Status)
                .await
                .map_err(|error| a206_runtime::error::report(&error))
        })
        .await
        .unwrap_or_else(|| Err(lost()))
    };
    let running = this
        .update(cx, |this, cx| {
            if this.generation != generation {
                return false;
            }
            let running = match status {
                Ok(report) => {
                    let running = report.phase == GatewayPhase::Running;
                    this.take_report(report);
                    running
                }
                Err(report) => {
                    this.link = Link::Offline(Some(report));
                    false
                }
            };
            cx.notify();
            running
        })
        .unwrap_or(false);
    if !running {
        return false;
    }
    let asked = this
        .update(cx, |this, _| {
            this.asked += 1;
            this.asked
        })
        .unwrap_or_default();
    let snapshot = on_io(async move {
        controller
            .call(Command::Snapshot)
            .await
            .map_err(|error| a206_runtime::error::report(&error))
    })
    .await
    .unwrap_or_else(|| Err(lost()))
    .and_then(Reply::into_result);
    this.update(cx, |this, cx| {
        if this.generation != generation {
            return false;
        }
        match snapshot {
            Ok(Reply::Snapshot(snapshot)) => {
                let streaming = snapshot.threads.iter().any(|t| t.state.is_active());
                if this.take_snapshot(asked, *snapshot) {
                    cx.notify();
                }
                streaming
            }
            Ok(_) => {
                this.link = Link::Offline(Some(ErrorReport::new(
                    ErrorKind::Protocol,
                    "the gateway answered something other than its state",
                )));
                cx.notify();
                false
            }
            Err(report) => {
                this.link = Link::Offline(Some(report));
                cx.notify();
                false
            }
        }
    })
    .unwrap_or(false)
}

/// The failure of a reply that is not `wanted`.
pub fn unexpected(wanted: &str) -> ErrorReport {
    ErrorReport::new(
        ErrorKind::Protocol,
        format!("the gateway answered something other than {wanted}"),
    )
}

/// Read something for `view`, which alone hears the answer. When the view is
/// gone by then, nobody needs it any more.
pub fn read<V: 'static>(
    gateway: &Entity<Gateway>,
    command: Command,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Result<Reply, ErrorReport>, &mut Context<V>) + 'static,
) {
    let answer = gateway.read(cx).exchange(command);
    cx.spawn(async move |view, cx| {
        let result = answer.await;
        view.update(cx, |view, cx| {
            done(view, result, cx);
            cx.notify();
        })
        .ok();
    })
    .detach();
}

/// Like [`read`], with the window available to update inputs or focus.
pub fn read_in<V: 'static>(
    gateway: &Entity<Gateway>,
    command: Command,
    window: &Window,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Result<Reply, ErrorReport>, &mut Window, &mut Context<V>) + 'static,
) {
    let answer = gateway.read(cx).exchange(command);
    cx.spawn_in(window, async move |view, cx| {
        let result = answer.await;
        view.update_in(cx, |view, window, cx| {
            done(view, result, window, cx);
            cx.notify();
        })
        .ok();
    })
    .detach();
}

/// Change something for `view`, which shows a refusal itself. A refusal that
/// comes after the view closed goes to the window's banner, labelled with
/// `doing`.
pub fn change<V: 'static>(
    gateway: &Entity<Gateway>,
    doing: &'static str,
    command: Command,
    window: &Window,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Result<Reply, ErrorReport>, &mut Window, &mut Context<V>) + 'static,
) {
    #[cfg(test)]
    gateway.update(cx, |gateway, _| gateway.sent.push(command.clone()));
    let answer = gateway.read(cx).exchange(command);
    let gateway = gateway.downgrade();
    cx.spawn_in(window, async move |view, cx| {
        let result = answer.await;
        let failed = result.as_ref().err().cloned();
        if let Some(report) = &failed {
            tracing::warn!(doing, error = %report, "gateway command failed");
        }
        let heard = view.update_in(cx, |view, window, cx| {
            done(view, result, window, cx);
            cx.notify();
        });
        gateway
            .update(cx, |gateway, cx| {
                if let (Err(_), Some(report)) = (heard, failed) {
                    gateway.failure = Some(Failure {
                        doing: doing.to_owned(),
                        report,
                    });
                    cx.notify();
                }
                gateway.refresh(cx);
            })
            .ok();
    })
    .detach();
}

/// Something a page reads beside the snapshot. It is read again whenever the
/// gateway's journal grew since, so a page shown stays current.
pub struct Fresh<T> {
    pub value: Option<T>,
    /// Why the latest read failed; the value before it stays.
    pub failure: Option<ErrorReport>,
    /// The journal's last event when it was last asked for.
    asked_at: Option<u64>,
    reading: bool,
    /// Which question the answers belong to; one to an earlier question is
    /// dropped.
    epoch: u64,
    /// The least time between two reads the journal asks for.
    pause: Duration,
    read_at: Option<Instant>,
    /// The page draws again when the pause is over.
    pausing: bool,
}

/// Whether to read a [`Fresh`] now.
#[derive(Debug, PartialEq, Eq)]
pub enum Due {
    /// The answer belongs to this epoch.
    Now(u64),
    /// Draw the page again after this long.
    After(Duration),
    No,
}

impl<T> Default for Fresh<T> {
    fn default() -> Self {
        Self {
            value: None,
            failure: None,
            asked_at: None,
            reading: false,
            epoch: 0,
            pause: Duration::ZERO,
            read_at: None,
            pausing: false,
        }
    }
}

impl<T> Fresh<T> {
    /// For what is read from a project's folder: that takes the gateway's
    /// computer some work, and a run makes the journal grow all the time.
    pub fn from_disk() -> Self {
        Self {
            pause: Duration::from_secs(2),
            ..Self::default()
        }
    }

    /// Whether to read `now`, at the journal's `event`: once per event.
    pub fn due(&mut self, event: u64, now: Instant) -> Due {
        if self.reading || self.asked_at == Some(event) {
            return Due::No;
        }
        let since = self.read_at.map(|at| now.saturating_duration_since(at));
        let rest = since.map_or(Duration::ZERO, |since| self.pause.saturating_sub(since));
        if self.asked_at.is_some() && !rest.is_zero() {
            return if std::mem::replace(&mut self.pausing, true) {
                Due::No
            } else {
                Due::After(rest)
            };
        }
        self.asked_at = Some(event);
        self.reading = true;
        self.read_at = Some(now);
        Due::Now(self.epoch)
    }

    /// Read now, whatever the journal says; an answer still under way is
    /// dropped. Returns the epoch the answer belongs to.
    fn start(&mut self) -> u64 {
        self.epoch += 1;
        self.reading = true;
        self.epoch
    }

    /// The answer to the read that `epoch` started. Returns whether it was
    /// taken.
    pub fn take(&mut self, epoch: u64, result: Result<T, ErrorReport>) -> bool {
        if epoch != self.epoch {
            return false;
        }
        self.reading = false;
        match result {
            Ok(value) => {
                self.value = Some(value);
                self.failure = None;
            }
            Err(report) => self.failure = Some(report),
        }
        true
    }

    /// Read again as soon as the page draws, keeping what is shown.
    pub fn again(&mut self) {
        self.epoch += 1;
        self.reading = false;
        self.asked_at = None;
    }

    /// The question changed: what is shown answers another one.
    pub fn forget(&mut self) {
        self.again();
        self.value = None;
        self.failure = None;
    }
}

/// Read `command` into the [`Fresh`] that `slot` finds in the view, when it
/// is due and the gateway is there to ask.
pub fn keep_fresh<V: 'static, T: 'static>(
    view: &mut V,
    gateway: &Entity<Gateway>,
    slot: fn(&mut V) -> &mut Fresh<T>,
    command: impl FnOnce(&V) -> Command,
    decode: fn(Reply) -> Result<T, ErrorReport>,
    cx: &mut Context<V>,
) {
    keep_fresh_by(
        view,
        gateway,
        slot,
        |view, line| {
            let command = command(view);
            async move { line.ask(command).await.and_then(decode) }
        },
        cx,
    );
}

/// Like [`keep_fresh`], for what takes more than one command to read.
pub fn keep_fresh_by<V: 'static, T: 'static, F>(
    view: &mut V,
    gateway: &Entity<Gateway>,
    slot: fn(&mut V) -> &mut Fresh<T>,
    ask: impl FnOnce(&V, Line) -> F,
    cx: &mut Context<V>,
) where
    F: Future<Output = Result<T, ErrorReport>> + 'static,
{
    let state = gateway.read(cx);
    if !(state.ready() && state.loaded) {
        return;
    }
    let event = state.snapshot.last_event;
    let line = state.line();
    let epoch = match slot(view).due(event, cx.background_executor().now()) {
        Due::Now(epoch) => epoch,
        Due::After(rest) => {
            cx.spawn(async move |view, cx| {
                cx.background_executor().timer(rest).await;
                view.update(cx, |view, cx| {
                    slot(view).pausing = false;
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }
        Due::No => return,
    };
    let answer = ask(view, line);
    cx.spawn(async move |view, cx| {
        let result = answer.await;
        view.update(cx, |view, cx| {
            slot(view).take(epoch, result);
            cx.notify();
        })
        .ok();
    })
    .detach();
}

/// Read what `slot` finds in the view once more, then go on with `then`: an
/// editor starts from what is there now, not from what the page read last. A
/// failure shows where the value does, and goes no further.
pub fn read_first<V: 'static, T: 'static, F>(
    view: &mut V,
    gateway: &Entity<Gateway>,
    slot: fn(&mut V) -> &mut Fresh<T>,
    ask: impl FnOnce(&V, Line) -> F,
    window: &Window,
    cx: &mut Context<V>,
    then: impl FnOnce(&mut V, &mut Window, &mut Context<V>) + 'static,
) where
    F: Future<Output = Result<T, ErrorReport>> + 'static,
{
    let answer = ask(view, gateway.read(cx).line());
    let epoch = slot(view).start();
    cx.spawn_in(window, async move |view, cx| {
        let result = answer.await;
        view.update_in(cx, |view, window, cx| {
            let read = result.is_ok();
            if slot(view).take(epoch, result) && read {
                then(view, window, cx);
            }
            cx.notify();
        })
        .ok();
    })
    .detach();
}

/// The agents, whose names every page shows.
pub fn agents(reply: Reply) -> Result<Agents, ErrorReport> {
    match reply {
        Reply::Agents(agents) => Ok(agents),
        _ => Err(unexpected("the agents")),
    }
}

/// What the agent `id` is called.
pub fn agent_name(id: &str, agents: Option<&Agents>) -> SharedString {
    let known = agents.and_then(|agents| agents.get(id));
    known
        .map_or_else(|| id.to_owned(), |agent| agent.name.clone())
        .into()
}

/// The agent profiles, and the teams of them.
pub type Crew = (AgentProfiles, AgentTeams);

/// Read the agent profiles and teams.
pub async fn crew(line: Line) -> Result<Crew, ErrorReport> {
    let Reply::AgentProfiles(profiles) = line.ask(Command::AgentProfiles).await? else {
        return Err(unexpected("agent profiles"));
    };
    let Reply::AgentTeams(teams) = line.ask(Command::AgentTeams).await? else {
        return Err(unexpected("agent teams"));
    };
    Ok((profiles, teams))
}

/// The window's gateway, for `target`.
pub fn register(target: Target, cx: &mut App) -> Entity<Gateway> {
    cx.new(|cx| Gateway::new(target, cx))
}

/// Gateway `name` of the profile `from` was opened on.
pub fn reach(
    from: &Entity<Gateway>,
    name: &str,
    cx: &mut App,
) -> Result<Entity<Gateway>, ErrorReport> {
    let missing = || ErrorReport::new(ErrorKind::Unavailable, "this window has no profile");
    let profile = from.read(cx).profile.clone().ok_or_else(missing)?;
    match &profile {
        Profile::Real(root) => {
            let target = Target {
                root: root.clone(),
                remote: None,
                gateway: Some(name.to_owned()),
            };
            Ok(register(target, cx))
        }
        #[cfg(any(test, feature = "preview"))]
        Profile::Sample(_) => {
            let known = profile.gateways()?;
            let target = known.iter().find(|known| known.name == name);
            let target = target.map(|known| known.target.clone());
            let before = from.read(cx);
            let (answers, vault) = (before.line().answers, before.vault.clone());
            Ok(cx.new(|_| Gateway {
                answers,
                vault,
                link: Link::Connected,
                loaded: true,
                name: Some(name.to_owned()),
                target,
                known,
                profile: Some(profile),
                ..Gateway::showing(Snapshot::default())
            }))
        }
    }
}
