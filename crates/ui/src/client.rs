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
/// Connect only to an explicit `--remote` or a saved setup. Without either, the
/// desktop and terminal clients open first-time setup instead of launching a gateway.
#[cfg(not(target_arch = "wasm32"))]
pub fn configure(root: std::path::PathBuf, remote: Option<String>) {
    if let Ok(mut profile) = PROFILE.lock() {
        *profile = Some((root.clone(), remote.clone()));
    }
    let pinned = remote.is_some();
    match a206_runtime::connection::resolve(&root, remote) {
        Ok(Some(target)) => connect(root, &target, pinned),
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
pub(crate) fn dispatch(mut state: State, command: Command) {
    let navigate = matches!(
        command,
        Command::CreateThread { .. }
            | Command::CreateSubagent { .. }
            | Command::CreateProfileSubagent { .. }
            | Command::StartTeam { .. }
            | Command::StartAgentConversation { .. }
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
                    destination = Some(Route::Chat {
                        id: thread.id,
                        split: None,
                        message: None,
                    });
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
    fn a_refusal_whose_view_is_gone_keeps_the_views_guidance_over_the_report() {
        let report = ErrorReport::new(ErrorKind::Conflict, "the agent changed");
        assert_eq!(unseen_report(report.clone(), None), report);
        let told = unseen_report(report.clone(), Some("Deleting did not finish."));
        assert_eq!(told.message, "Deleting did not finish.");
        assert_eq!(told.kind, ErrorKind::Conflict);
        assert_eq!(told.source.as_deref(), Some(&report));
    }
}
