//! The connection to the gateway: which one this client talks to, commands
//! and gateway control, and polling its state into [`State`].
use crate::{State, error, route::Route};
use a206_core::{
    Command, ErrorKind, ErrorReport, GatewayAction, GatewayPhase, GatewayReport, Reply,
};
use fc_dioxus::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) static CLIENT: std::sync::Mutex<Option<a206_runtime::control::GatewayController>> =
    std::sync::Mutex::new(None);
/// Profile root and any `--remote` override, kept for first-time setup.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) static PROFILE: std::sync::Mutex<Option<(std::path::PathBuf, Option<String>)>> =
    std::sync::Mutex::new(None);
/// A saved setup that could not be loaded; the setup screen shows it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) static SETUP_ERROR: std::sync::Mutex<Option<ErrorReport>> = std::sync::Mutex::new(None);
/// The name of the profile's gateway `CLIENT` talks to; `None` for an
/// endpoint named with `--remote`, or before setup.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) static ACTIVE_NAME: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// Connect only to an explicit `--remote`, a gateway of the profile named
/// with `--gateway`, or the profile's default. Without a saved setup, the
/// desktop and terminal clients open first-time setup instead of launching
/// a gateway.
#[cfg(not(target_arch = "wasm32"))]
pub fn configure(root: std::path::PathBuf, remote: Option<String>, gateway: Option<String>) {
    use a206_runtime::connection;
    if let Ok(mut profile) = PROFILE.lock() {
        *profile = Some((root.clone(), remote.clone()));
    }
    let pinned = remote.is_some();
    let name = match (&remote, gateway.clone()) {
        (Some(_), _) => None,
        (None, Some(name)) => Some(name),
        (None, None) => connection::load(&root)
            .ok()
            .flatten()
            .map(|profile| profile.default_name().to_owned()),
    };
    match connection::resolve(&root, connection::Selection { remote, gateway }) {
        Ok(Some(target)) => {
            connect(root, &target, pinned);
            set_active_name(name);
        }
        Ok(None) => {}
        Err(error) => {
            if let Ok(mut slot) = SETUP_ERROR.lock() {
                // Traced where it occurred; kept structured for the setup screen.
                *slot = Some(a206_runtime::error::report(&error));
            }
        }
    }
}
/// The target `CLIENT` talks to, and whether it came from `--remote`, for the
/// setup screen.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) static TARGET: std::sync::Mutex<Option<(a206_core::GatewayTarget, bool)>> =
    std::sync::Mutex::new(None);
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn connect(root: std::path::PathBuf, target: &a206_core::GatewayTarget, pinned: bool) {
    if let Ok(mut client) = CLIENT.lock() {
        *client = Some(a206_runtime::control::GatewayController::new(
            root,
            target.remote().map(str::to_owned),
        ));
    }
    if let Ok(mut active) = TARGET.lock() {
        *active = Some((target.clone(), pinned));
    }
}
/// Whether the gateway in use runs on this computer, so a path the user
/// picks here names the same file there. Never on the web.
pub(crate) fn gateway_is_local() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        TARGET
            .lock()
            .ok()
            .is_some_and(|target| matches!(*target, Some((a206_core::GatewayTarget::Local, _))))
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}
/// The id the gateway in use last reported (GW-024), which links carry so
/// they never open on another gateway that took over its name. Kept while
/// the gateway is stopped; forgotten when the window turns to another.
static ACTIVE_IDENTITY: std::sync::Mutex<Option<uuid::Uuid>> = std::sync::Mutex::new(None);
pub(crate) fn active_identity() -> Option<uuid::Uuid> {
    ACTIVE_IDENTITY.lock().ok().and_then(|id| *id)
}
/// Remember the id in `report`. Every answer from a gateway replaces it,
/// one without an id too, so a gateway that took over the endpoint never
/// passes for the one before; only a report with no answer (a stopped or
/// unreachable gateway) keeps the last.
fn note_identity(report: &GatewayReport) {
    if let Ok(mut active) = ACTIVE_IDENTITY.lock() {
        *active = noted(*active, report);
    }
}
fn noted(last: Option<uuid::Uuid>, report: &GatewayReport) -> Option<uuid::Uuid> {
    match &report.info {
        Some(info) => info.identity,
        None => last,
    }
}
/// The window turns to another gateway, or another setup: its id is unknown.
pub(crate) fn forget_identity() {
    if let Ok(mut active) = ACTIVE_IDENTITY.lock() {
        *active = None;
    }
}
/// The name of the profile's gateway in use, to tell a confirmation given
/// for one gateway from a later one; `None` on the web, which has one.
pub(crate) fn active_name() -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        ACTIVE_NAME.lock().ok().and_then(|name| name.clone())
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}
/// Whether this client's controller waits to restart the gateway in use
/// once idle. That restart lives in the controller, which a switch drops,
/// so the client keeps it until the restart is done or cancelled. A drain
/// another client left behind holds nothing here and does not keep it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn restart_pending(report: Option<&GatewayReport>) -> bool {
    report.is_some_and(|report| report.pending_restart)
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn set_active_name(name: Option<String>) {
    if let Ok(mut active) = ACTIVE_NAME.lock() {
        *active = name;
    }
}
/// One gateway of the client's profile, as the Gateway page offers it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GatewayChoice {
    pub(crate) name: String,
    /// Where it runs: this computer, or its SSH endpoint.
    pub(crate) place: String,
    /// The gateway this client talks to now.
    pub(crate) active: bool,
}
/// The profile's gateways, the default first, marking `active`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn choices(
    profile: &a206_core::GatewayConnection,
    active: Option<&str>,
) -> Vec<GatewayChoice> {
    profile
        .all()
        .map(|(name, target)| GatewayChoice {
            name: name.to_owned(),
            place: match target {
                a206_core::GatewayTarget::Local => "This computer".to_owned(),
                a206_core::GatewayTarget::Ssh { endpoint } => endpoint.clone(),
            },
            active: active == Some(name),
        })
        .collect()
}
/// The gateways this client may switch between: none when started with
/// `--remote`, whose endpoint is not one of the profile's.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn profile_choices() -> Vec<GatewayChoice> {
    let pinned = TARGET
        .lock()
        .ok()
        .and_then(|target| target.as_ref().map(|(_, pinned)| *pinned))
        .unwrap_or(false);
    let Some((root, _)) = PROFILE.lock().ok().and_then(|profile| profile.clone()) else {
        return vec![];
    };
    if pinned {
        return vec![];
    }
    let active = ACTIVE_NAME.lock().ok().and_then(|name| name.clone());
    match a206_runtime::connection::load(&root) {
        Ok(Some(profile)) => choices(&profile, active.as_deref()),
        // A damaged profile is the setup screen's to show.
        Ok(None) | Err(_) => vec![],
    }
}
/// Talk to the profile's gateway called `name` from now on. What was shown
/// came from the gateway before, so the snapshot is emptied, the window goes
/// Home and the new gateway is read afresh.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn switch_gateway(state: State, name: &str) -> Result<(), ErrorReport> {
    switch_gateway_to(state, name, Route::Workspace {})
}
/// [`switch_gateway`], then open `destination` there, as a link that named
/// the gateway asks.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn switch_gateway_to(
    mut state: State,
    name: &str,
    destination: Route,
) -> Result<(), ErrorReport> {
    use a206_runtime::connection;
    if state.gateway_busy.peek().is_some() {
        return Err(ErrorReport::new(
            ErrorKind::Conflict,
            "wait for the gateway action in progress before switching gateways",
        ));
    }
    if restart_pending(state.gateway.peek().as_ref()) {
        // This client's controller restarts it once idle; switching would
        // drop that controller and leave the gateway refusing new work.
        return Err(ErrorReport::new(
            ErrorKind::Conflict,
            "the gateway in use waits to restart when idle; cancel the restart or wait for it before switching gateways",
        ));
    }
    let (root, _) = PROFILE
        .lock()
        .ok()
        .and_then(|profile| profile.clone())
        .ok_or_else(|| ErrorReport::new(ErrorKind::Internal, "this client has no profile"))?;
    let target = connection::require(
        &root,
        connection::Selection {
            remote: None,
            gateway: Some(name.to_owned()),
        },
    )
    .map_err(|error| a206_runtime::error::report(&error))?;
    connect(root, &target, false);
    set_active_name(Some(name.to_owned()));
    // A poll already on its way reports the old gateway; the new
    // generation makes `refresh` drop it.
    let generation = state.gateway_generation.peek().wrapping_add(1);
    state.gateway_generation.set(generation);
    state.data.set(crate::state::empty_snapshot());
    state.loaded.set(false);
    state.connected.set(false);
    forget_identity();
    state.gateway.set(None);
    state.outage.set(None);
    state.error.set(None);
    state.navigator.push(destination);
    dioxus::core::spawn_forever(refresh(state));
    Ok(())
}
/// True until this client has a gateway to talk to.
pub(crate) fn setup_required() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        CLIENT
            .lock()
            .map(|client| client.is_none())
            .unwrap_or(false)
    }
    #[cfg(target_arch = "wasm32")]
    {
        // The bridge is asked once the shell mounts; see `Shell`.
        false
    }
}

/// Send a command; a gateway-reported failure arrives as `Err` with its causes.
pub(crate) async fn call(command: Command) -> Result<Reply, ErrorReport> {
    let operation = command.name();
    #[cfg(test)]
    if let Some(reply) = crate::state::answer(&command) {
        return reply.into_result();
    }
    let result = request(command).await.and_then(Reply::into_result);
    if let Err(report) = &result {
        error::record(operation, report);
    }
    result
}
#[cfg(not(target_arch = "wasm32"))]
fn controller() -> Result<a206_runtime::control::GatewayController, ErrorReport> {
    if crate::state::gateway_stand_in() {
        return Err(ErrorReport::new(
            ErrorKind::Unavailable,
            "a test's snapshot stands in for the gateway",
        ));
    }
    CLIENT
        .lock()
        .map_err(|_| ErrorReport::new(ErrorKind::Internal, "connection lock poisoned"))?
        .clone()
        .ok_or_else(|| ErrorReport::new(ErrorKind::Unavailable, "gateway is not configured"))
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn request(command: Command) -> Result<Reply, ErrorReport> {
    controller()?
        .call(command)
        .await
        .map_err(|error| a206_runtime::error::report(&error))
}
#[cfg(target_arch = "wasm32")]
pub(crate) async fn request(command: Command) -> Result<Reply, ErrorReport> {
    crate::web_client::web_request("/api/command", command).await
}
pub(crate) async fn control(action: GatewayAction) -> Result<GatewayReport, ErrorReport> {
    #[cfg(target_arch = "wasm32")]
    let result = crate::web_client::web_request("/api/gateway", action).await;
    #[cfg(not(target_arch = "wasm32"))]
    let result = match controller() {
        Ok(client) => client
            .control(action)
            .await
            .map_err(|error| a206_runtime::error::report(&error)),
        Err(report) => Err(report),
    };
    if let Err(report) = &result {
        error::record(action.name(), report);
    }
    result
}
pub(crate) fn control_gateway(state: State, action: GatewayAction) {
    control_gateway_with(state, action, |_| false);
}

/// Runs a gateway lifecycle action. `on_failure` receives any resulting
/// structured [`ErrorReport`] and returns `true` when the initiating view
/// displays it directly, keeping the shell banner from duplicating it behind
/// an open modal.
pub(crate) fn control_gateway_with(
    mut state: State,
    action: GatewayAction,
    on_failure: impl FnOnce(ErrorReport) -> bool + 'static,
) {
    if state.gateway_busy.peek().is_some() {
        return;
    }
    // A sealed gateway starts only from an unlock, with the pairing its
    // main broker hands over; the ordinary launcher would start an unsealed
    // one that refuses the environment's directory. So an environment's
    // window refuses every action that stops or starts it, before anything
    // stops: locking and unlocking again is how it restarts.
    if !sealed_may(action, crate::environment_window()) {
        let report = ErrorReport::new(
            ErrorKind::Conflict,
            "An environment's gateway starts and stops only with the environment. Lock it, then unlock it again to restart its gateway.",
        );
        if !on_failure(report.clone()) {
            state.error.set(Some(report));
        }
        return;
    }
    state.gateway_busy.set(Some(action));
    let generation = state.gateway_generation.peek().wrapping_add(1);
    state.gateway_generation.set(generation);
    // Detached at root scope so dismissing the Gateway dialog (e.g., via
    // browser Back/Forward) cannot cancel the lifecycle request before
    // `gateway_busy` clears and the outcome reaches shell state.
    dioxus::core::spawn_forever(async move {
        let failure = match control(action).await {
            Ok(report) => {
                state.connected.set(report.phase == GatewayPhase::Running);
                let failure = report.failure_report();
                note_identity(&report);
                state.gateway.set(Some(report));
                failure
            }
            Err(error) => {
                state.connected.set(false);
                Some(error)
            }
        };
        state.gateway_busy.set(None);
        refresh(state).await;
        if generation == *state.gateway_generation.peek() {
            let shell_error = match failure {
                Some(report) if on_failure(report.clone()) => None,
                other => other,
            };
            state.error.set(shell_error);
        }
    });
}
/// Whether a window may ask for `action`: an environment's window only
/// reads its gateway's state or reconnects to it.
fn sealed_may(action: GatewayAction, environment: bool) -> bool {
    !environment || matches!(action, GatewayAction::Status | GatewayAction::Reconnect)
}
#[cfg(test)]
#[test]
fn an_environment_window_never_starts_or_stops_its_gateway() {
    use GatewayAction::*;
    for action in [Start, Stop, Restart, RestartWhenIdle, CancelRestart] {
        assert!(!sealed_may(action, true), "{action:?}");
        assert!(sealed_may(action, false), "{action:?}");
    }
    assert!(sealed_may(Status, true) && sealed_may(Reconnect, true));
}
/// How a save that a form sent went. The form stays open, with what was
/// typed, until the gateway has answered: a rejected save is shown in the
/// form, where it can be corrected, and only a saved one closes it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Saving(Signal<Save>);

#[derive(Clone, PartialEq, Default)]
enum Save {
    #[default]
    Idle,
    Sending,
    Rejected(ErrorReport),
    Saved,
}

impl Saving {
    pub(crate) fn use_new() -> Self {
        Self(use_signal(Save::default))
    }
    /// The gateway has not answered yet.
    pub(crate) fn sending(self) -> bool {
        *self.0.read() == Save::Sending
    }
    /// The gateway took the save.
    pub(crate) fn saved(self) -> bool {
        *self.0.read() == Save::Saved
    }
    /// Why the gateway refused the save, until the next one is sent.
    pub(crate) fn rejected(self) -> Option<ErrorReport> {
        match &*self.0.read() {
            Save::Rejected(report) => Some(report.clone()),
            _ => None,
        }
    }
    /// Put the refusal away.
    pub(crate) fn dismiss(mut self) {
        self.0.set(Save::Idle);
    }
    /// Record how it went. False once the form is gone, so the caller can
    /// report it somewhere that is still shown.
    fn settle(mut self, save: Save) -> bool {
        self.0.try_write().map(|mut slot| *slot = save).is_ok()
    }
}

/// Sends a form's `command` and tells the form how it went, instead of the
/// shell: a dialog covers the shell's notices, and a form that closed before
/// the answer came would have lost what was typed.
pub(crate) fn submit(mut state: State, command: Command, saving: Saving) {
    if !saving.settle(Save::Sending) {
        return;
    }
    dioxus::core::spawn_forever(async move {
        let outcome = call(command).await.map(|_| ());
        state.status.set(String::new());
        match &outcome {
            Ok(()) => state.error.set(None),
            // A rejected command does not mean the gateway went away.
            Err(error) if error.kind == ErrorKind::Unavailable => state.connected.set(false),
            Err(_) => {}
        }
        refresh(state).await;
        match outcome {
            Ok(()) => {
                saving.settle(Save::Saved);
            }
            Err(error) => {
                if !saving.settle(Save::Rejected(error.clone())) {
                    state.error.set(Some(error));
                }
            }
        }
    });
}

/// Sends a change made from a page or dialog as the app's own, so it is
/// seen through even if that view is left before the answer. While that is
/// still shown, it learns how it went (`busy` and `failure`) and `done` runs
/// with whether the change was taken, so a view can read again after any
/// outcome. Once the view is gone, a refusal goes to the shell's error
/// notice instead, headed by `unseen` when given: the guidance the view
/// would have shown beside it, with the gateway's report kept as its cause.
pub(crate) fn send_from(
    mut state: State,
    command: Command,
    mut busy: Signal<bool>,
    mut failure: Signal<Option<ErrorReport>>,
    unseen: Option<&'static str>,
    done: impl FnOnce(bool) + 'static,
) {
    dioxus::core::spawn_forever(async move {
        let outcome = match call(command).await {
            Ok(Reply::Error(report)) | Err(report) => Err(report),
            Ok(_) => Ok(()),
        };
        let shown = busy.try_write().map(|mut busy| *busy = false).is_ok();
        let taken = outcome.is_ok();
        if let Err(report) = outcome {
            let told = failure
                .try_write()
                .map(|mut failure| *failure = Some(report.clone()))
                .is_ok();
            if !told {
                state.error.set(Some(unseen_report(report, unseen)));
            }
        }
        if shown {
            done(taken);
        }
    });
}

/// The shell's notice for a refusal whose view is gone: the view's guidance,
/// if it had any, over the gateway's own report.
fn unseen_report(report: ErrorReport, unseen: Option<&'static str>) -> ErrorReport {
    match unseen {
        Some(guidance) => ErrorReport::new(report.kind, guidance).caused_by(report),
        None => report,
    }
}

/// Sends `command` to the gateway and takes in what it answers. The command
/// is the app's, not the caller's: it is seen through even when the
/// component that sent it is gone, as a dialog is once its form is submitted.
/// Commands introduced with multi-source model browsing and resumable/grouped
/// downloads that require `GatewayInfo::model_sources == true`.
fn requires_model_sources(command: &Command) -> bool {
    matches!(
        command,
        Command::ListOpenFaceMirrors
            | Command::SearchModelSource { .. }
            | Command::ListModelSourceFiles { .. }
            | Command::DownloadModelFiles { .. }
            | Command::PauseDownload { .. }
            | Command::ResumeDownload { .. }
            | Command::PauseDownloadGroup { .. }
            | Command::ResumeDownloadGroup { .. }
            | Command::CancelDownloadGroup { .. }
    )
}

/// If the running gateway is known to predate `GatewayInfo::model_sources`,
/// return actionable restart guidance instead of sending an unsupported command.
///
/// Gateways built after #416 (resumable downloads) and before #419
/// (`GatewayInfo::model_sources`) still decode `model_sources` as `false` while
/// reporting `download.resumable = true` in the snapshot, so individual
/// `PauseDownload` / `ResumeDownload` commands for a download already reported
/// as resumable are permitted.
pub(crate) fn unsupported_model_source_command(
    command: &Command,
    gateway: Option<&GatewayReport>,
    downloads: &[a206_core::Download],
) -> Option<ErrorReport> {
    if !requires_model_sources(command) {
        return None;
    }
    let report = gateway?;
    if report.phase != GatewayPhase::Running {
        return None;
    }
    let info = report.info.as_ref()?;
    if info.model_sources {
        return None;
    }
    if let Command::PauseDownload { id } | Command::ResumeDownload { id } = command
        && downloads.iter().any(|d| d.id == *id && d.resumable)
    {
        return None;
    }
    Some(ErrorReport::new(
        ErrorKind::Protocol,
        "The running gateway is an older build that does not support this feature yet. Restart the gateway from the banner above or Settings → Gateway.",
    ))
}

pub(crate) fn dispatch(state: State, command: Command) {
    dispatch_or(state, command, || ());
}

/// Like [`dispatch`], for a command that something is lost with when the
/// gateway does not take it: `refused` puts that back.
pub(crate) fn dispatch_or(mut state: State, command: Command, refused: impl FnOnce() + 'static) {
    let blocked = unsupported_model_source_command(
        &command,
        state.gateway.peek().as_ref(),
        &state.data.peek().downloads,
    );
    if let Some(error) = blocked {
        state.status.set(String::new());
        state.error.set(Some(error));
        refused();
        return;
    }
    let navigate = matches!(
        command,
        Command::CreateThread { .. }
            | Command::CreateSubagent { .. }
            | Command::CreateProfileSubagent { .. }
            | Command::CreateHelper { .. }
            | Command::StartTeam { .. }
            | Command::StartAgentConversation { .. }
            | Command::ForkThread { .. }
    );
    // A task dialog opened while the command was out (Import from the menu,
    // say) keeps its place: moving to the new conversation would close it
    // with its work unshown. The conversation is in the list either way. A
    // task that sent the command itself, Get started's first conversation,
    // still moves on to it.
    let tasks: Option<crate::tasks::Tasks> = try_consume_context();
    let sent_from = tasks.and_then(crate::tasks::Tasks::current);
    dioxus::core::spawn_forever(async move {
        let mut destination = None;
        let unreachable = |report: &ErrorReport| report.kind == ErrorKind::Unavailable;
        match call(command).await {
            Ok(Reply::Thread(thread)) => {
                if navigate {
                    destination = Some(Route::chat(thread.id));
                }
                state.status.set(String::new());
                state.error.set(None);
            }
            Ok(Reply::Text(text)) => {
                state.status.set(text);
                state.error.set(None);
            }
            Ok(_) => {
                state.status.set(String::new());
                state.error.set(None);
            }
            Err(error) => {
                // A rejected command does not mean the gateway went away.
                if unreachable(&error) {
                    state.connected.set(false);
                }
                state.status.set(String::new());
                state.error.set(Some(error));
                refused();
            }
        }
        refresh(state).await;
        let now = tasks.and_then(crate::tasks::Tasks::current);
        let moves_on = crate::tasks::may_leave(sent_from, now);
        if let Some(route) = destination.filter(|_| moves_on) {
            state.navigator.push(route);
        }
    });
}
/// Selects the best validated [`a206_core::ModelKey`] from `provider`'s current
/// catalog: prefers `preferred_model`, then the global `default_model` if it
/// belongs to `provider`, then the first catalog entry.
pub(crate) fn choose_provider_model(
    snapshot: &a206_core::Snapshot,
    provider: uuid::Uuid,
    preferred_model: Option<&str>,
) -> Option<a206_core::ModelKey> {
    let catalog = snapshot.catalog(provider)?;
    if let Some(preferred) = preferred_model
        && let Some(found) = catalog.models.iter().find(|m| m.key.model == preferred)
    {
        return Some(found.key.clone());
    }
    if let Some(default_key) = snapshot.settings.default_model.as_ref()
        && default_key.provider == provider
        && catalog.models.iter().any(|m| m.key == *default_key)
    {
        return Some(default_key.clone());
    }
    catalog.models.first().map(|m| m.key.clone())
}

/// Creates a new conversation, binds it to a validated model from `provider`'s
/// catalog when available, and navigates to it on `state.navigator`.
pub(crate) fn start_chat_with_provider(
    mut state: State,
    provider: uuid::Uuid,
    preferred_model: Option<String>,
) {
    let chosen_model =
        choose_provider_model(&state.data.peek(), provider, preferred_model.as_deref());
    // Detached at root scope so closing the initiating Settings modal cannot
    // cancel thread creation or navigation.
    dioxus::core::spawn_forever(async move {
        let unreachable = |report: &ErrorReport| report.kind == ErrorKind::Unavailable;
        match call(Command::CreateThread {
            title: "New conversation".into(),
            mode: a206_core::Mode::Chat,
        })
        .await
        {
            Ok(Reply::Thread(thread)) => {
                let id = thread.id;
                state.status.set(String::new());
                state.error.set(None);
                if let Some(model) = chosen_model
                    && let Err(error) = call(Command::ConfigureThread {
                        id,
                        mode: a206_core::Mode::Chat,
                        model: Some(model),
                        subagent_models: std::collections::BTreeSet::new(),
                    })
                    .await
                {
                    if unreachable(&error) {
                        state.connected.set(false);
                    }
                    state.error.set(Some(error));
                }
                refresh(state).await;
                state.navigator.push(Route::Chat {
                    gateway: crate::gateway_link::GatewayLink::here(),
                    id,
                    split: None,
                    message: None,
                });
            }
            Ok(_) => {
                state.status.set(String::new());
                state.error.set(None);
                refresh(state).await;
            }
            Err(error) => {
                if unreachable(&error) {
                    state.connected.set(false);
                }
                state.status.set(String::new());
                state.error.set(Some(error));
                refresh(state).await;
            }
        }
    });
}

pub(crate) async fn refresh(mut state: State) {
    if state.gateway_busy.peek().is_some() {
        return;
    }
    let generation = *state.gateway_generation.peek();
    let report = control(GatewayAction::Status).await;
    if generation != *state.gateway_generation.peek() {
        return;
    }
    match report {
        Ok(report) => {
            let running = report.phase == GatewayPhase::Running;
            // The controller answered; its probe's failure, if any, is the outage.
            // A running gateway or a deliberate stop clears it. Command errors
            // stay until dismissed.
            set_outage(state, report.failure_report());
            set_changed(state.connected, running);
            note_identity(&report);
            set_changed(state.gateway, Some(report));
            if !running {
                return;
            }
        }
        Err(error) => {
            state.connected.set(false);
            set_outage(state, Some(error));
            return;
        }
    }
    if state.gateway_busy.peek().is_some() {
        return;
    }
    let snapshot = call(Command::Snapshot).await;
    if generation != *state.gateway_generation.peek() {
        return;
    }
    match snapshot {
        Ok(Reply::Snapshot(snapshot)) => {
            set_changed(state.data, *snapshot);
            set_changed(state.loaded, true);
            set_changed(state.connected, true);
        }
        Err(error) => {
            state.connected.set(false);
            set_outage(state, Some(error));
        }
        _ => {}
    }
}
/// Connection failures found by polling, kept apart from command failures so a
/// later successful poll clears only what polling reported.
fn set_outage(state: State, outage: Option<ErrorReport>) {
    set_changed(state.outage, outage);
}
/// Sets `signal` only to a different value. Every poll reports the same state
/// most of the time, and setting a signal re-renders its readers even when
/// nothing changed.
fn set_changed<T: PartialEq + 'static>(mut signal: Signal<T>, value: T) {
    if *signal.peek() != value {
        signal.set(value);
    }
}

#[cfg(test)]
mod unseen_tests {
    use super::*;

    #[test]
    fn every_answer_from_a_gateway_replaces_the_id_it_is_known_by() {
        let first = uuid::Uuid::new_v4();
        let answer = |identity| {
            GatewayReport::new(
                "lab".into(),
                GatewayPhase::Running,
                Some(a206_core::GatewayInfo {
                    pid: 1,
                    version: String::new(),
                    protocol: 0,
                    uptime_seconds: 0,
                    data_dir: String::new(),
                    active_runs: 0,
                    active_downloads: 0,
                    accepting_work: None,
                    vault_paired: None,
                    tool_defaults: true,
                    build: None,
                    active_background: 0,
                    identity,
                    model_sources: true,
                    executable_replaced: false,
                    pushes: false,
                }),
                None,
            )
        };
        assert_eq!(noted(None, &answer(Some(first))), Some(first));
        // A gateway now at the endpoint that reports no id is not the last.
        assert_eq!(noted(Some(first), &answer(None)), None);
        // A stopped gateway gives no answer: the last id stands.
        let stopped = GatewayReport::new("lab".into(), GatewayPhase::Stopped, None, None);
        assert_eq!(noted(Some(first), &stopped), Some(first));
    }

    #[test]
    fn a_refusal_whose_view_is_gone_keeps_the_views_guidance_over_the_report() {
        let report = ErrorReport::new(ErrorKind::Conflict, "the agent changed");
        assert_eq!(unseen_report(report.clone(), None), report);
        let told = unseen_report(report.clone(), Some("Deleting did not finish."));
        assert_eq!(told.message, "Deleting did not finish.");
        assert_eq!(told.kind, ErrorKind::Conflict);
        assert_eq!(told.source.as_deref(), Some(&report));
    }

    #[test]
    fn choose_provider_model_prefers_explicit_then_provider_default_then_first() {
        use a206_core::{Catalog, ModelInfo, ModelKey, ProviderApi, ProviderConfig};
        use uuid::Uuid;

        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let m1a = format!("m-{}", Uuid::new_v4().simple());
        let m1b = format!("m-{}", Uuid::new_v4().simple());
        let m2 = format!("m-{}", Uuid::new_v4().simple());
        let info = |provider: Uuid, model: &str| ModelInfo {
            key: ModelKey {
                provider,
                model: model.to_owned(),
            },
            name: model.to_owned(),
            context_limit: None,
            output_limit: None,
            input_cost_per_token: None,
            output_cost_per_token: None,
            image_input: None,
            reasoning: None,
            reasoning_efforts: vec![],
            reasoning_object: false,
        };
        let mut snap = crate::empty_snapshot();
        snap.settings.providers.push(ProviderConfig {
            id: p1,
            label: "One".into(),
            base_url: "https://one.test/v1".into(),
            credential: None,
            api: ProviderApi::default(),
            shared: false,
        });
        snap.settings.providers.push(ProviderConfig {
            id: p2,
            label: "Two".into(),
            base_url: "https://two.test/v1".into(),
            credential: None,
            api: ProviderApi::default(),
            shared: false,
        });
        snap.catalogs.push(Catalog {
            provider: p1,
            source: "api".into(),
            fetched_at: 1,
            expires_at: u64::MAX,
            models: vec![info(p1, &m1a), info(p1, &m1b)],
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        snap.catalogs.push(Catalog {
            provider: p2,
            source: "api".into(),
            fetched_at: 1,
            expires_at: u64::MAX,
            models: vec![info(p2, &m2)],
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        snap.settings.default_model = Some(ModelKey {
            provider: p1,
            model: m1b.clone(),
        });

        // Clicking p2 ignores p1's global default and picks p2's model.
        assert_eq!(
            choose_provider_model(&snap, p2, None),
            Some(ModelKey {
                provider: p2,
                model: m2,
            })
        );
        // Clicking p1 with no preferred model uses p1's default_model (m1b).
        assert_eq!(
            choose_provider_model(&snap, p1, None),
            Some(ModelKey {
                provider: p1,
                model: m1b,
            })
        );
        // Explicit preferred model on p1 (e.g. Joshua loaded model) wins over default.
        assert_eq!(
            choose_provider_model(&snap, p1, Some(&m1a)),
            Some(ModelKey {
                provider: p1,
                model: m1a,
            })
        );
    }

    #[test]
    fn unsupported_model_source_command_gates_only_gateways_without_model_sources() {
        let make_report = |build: &str, model_sources: bool| {
            GatewayReport::new(
                "Local".into(),
                GatewayPhase::Running,
                Some(a206_core::GatewayInfo {
                    pid: 77,
                    version: "0.1.0".into(),
                    protocol: 1,
                    uptime_seconds: 10,
                    data_dir: "/tmp".into(),
                    active_runs: 0,
                    active_downloads: 1,
                    accepting_work: Some(true),
                    vault_paired: Some(true),
                    tool_defaults: true,
                    build: Some(build.to_owned()),
                    active_background: 0,
                    identity: None,
                    model_sources,
                    executable_replaced: false,
                    pushes: false,
                }),
                None,
            )
        };
        let dl_id = a206_core::Id::new_v4();
        let pause = Command::PauseDownload { id: dl_id };
        let resume = Command::ResumeDownload { id: dl_id };
        let cancel = Command::CancelDownload { id: dl_id };
        let mirrors = Command::ListOpenFaceMirrors;
        let resumable_download = a206_core::Download {
            id: dl_id,
            name: "model.gguf".into(),
            source: "https://example.invalid/model.gguf".into(),
            received: 1024,
            total: Some(4096),
            state: a206_core::DownloadState::Running,
            error: None,
            failure: None,
            joshua_instance: None,
            sha256: None,
            group: None,
            transport: a206_core::DownloadTransport::Http,
            peers: None,
            resumable: true,
        };
        let non_resumable_download = a206_core::Download {
            resumable: false,
            ..resumable_download.clone()
        };

        // Pre-#416 gateway (model_sources: false, download not resumable) blocks PauseDownload
        // and OpenFace commands with Protocol guidance while allowing CancelDownload.
        let legacy = make_report("0.1.0+legacy", false);
        let blocked =
            unsupported_model_source_command(&pause, Some(&legacy), &[non_resumable_download])
                .expect("legacy gateway must guard non-resumable PauseDownload");
        assert_eq!(blocked.kind, ErrorKind::Protocol);
        assert!(blocked.message.contains("Restart the gateway"));
        assert!(unsupported_model_source_command(&mirrors, Some(&legacy), &[]).is_some());
        assert!(unsupported_model_source_command(&cancel, Some(&legacy), &[]).is_none());

        // #416–#418 gateway (model_sources: false, but download reported resumable: true)
        // permits individual PauseDownload and ResumeDownload while still gating newer
        // model-source commands.
        let downloads = [resumable_download];
        assert!(unsupported_model_source_command(&pause, Some(&legacy), &downloads).is_none());
        assert!(unsupported_model_source_command(&resume, Some(&legacy), &downloads).is_none());
        assert!(unsupported_model_source_command(&mirrors, Some(&legacy), &downloads).is_some());

        // Different build with model_sources: true allows PauseDownload and OpenFace commands.
        let compat = make_report("0.1.0+other-compatible", true);
        assert!(unsupported_model_source_command(&pause, Some(&compat), &[]).is_none());
        assert!(unsupported_model_source_command(&mirrors, Some(&compat), &[]).is_none());
    }
}
