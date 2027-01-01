//! Proactive popup dialog when the running gateway is not paired with the vault.
//!
//! Without a vault pairing the gateway cannot use saved provider credentials or
//! refresh provider model catalogs. When the running gateway is also on an
//! older build than this client, this dialog prompts the user to restart the
//! gateway *before* pairing — and offers a one-step **Restart and pair** action
//! when the local vault is already unlocked so the user never has to pair twice.
//!
//! This component watches only `State::gateway`, `State::gateway_busy`, and
//! sibling overlay visibility via focused memos (never `State::data`), so
//! streamed chat replies never re-render it.

use super::{
    panel::{broker_refused, failure},
    take,
};
use crate::{
    State,
    error::ErrorNotice,
    overlays::{Overlays, SettingsSection},
    vault_backend::Session,
};
use a206_core::{BUILD_ID, GatewayAction, GatewayPhase, GatewayReport, VaultReply};
use a206_vault_channel::{Code as BrokerError, Request, Secret as WireSecret};
use fc_dioxus::prelude::*;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum PromptKind {
    Hidden,
    PairUnlocked { totp_enrolled: bool },
    OpenSecurity { locked: bool },
    RemoteGateway(String),
}

/// Summary of an unpaired running gateway consumed by [`VaultPairingDialog`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct UnpairedGateway {
    pub(super) pid: u32,
    pub(super) outdated: bool,
    pub(super) active_work: usize,
    pub(super) pending_restart: bool,
    pub(super) accepting_work: bool,
    pub(super) remote: bool,
    pub(super) build: Option<String>,
}

impl UnpairedGateway {
    pub(super) fn is_draining(&self) -> bool {
        self.pending_restart || !self.accepting_work
    }
}

/// Returns details of the running gateway when it explicitly reports
/// `vault_paired == Some(false)`.
pub(super) fn unpaired_gateway(report: Option<&GatewayReport>) -> Option<UnpairedGateway> {
    let report = report?;
    if report.phase != GatewayPhase::Running {
        return None;
    }
    let info = report.info.as_ref()?;
    if info.vault_paired != Some(false) {
        return None;
    }
    Some(UnpairedGateway {
        pid: info.pid,
        outdated: info.is_outdated(BUILD_ID),
        active_work: info.active_work(),
        pending_restart: report.pending_restart,
        accepting_work: info.accepting_work != Some(false),
        remote: is_remote_target(&report.target),
        build: info.build.clone(),
    })
}

fn is_remote_target(target: &str) -> bool {
    !target.starts_with("Local") && !target.is_empty()
}

/// Decide which prompt to show for a local broker status.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn prompt_for_status(exists: bool, unlocked: bool, totp_enrolled: bool) -> PromptKind {
    if !exists {
        PromptKind::Hidden
    } else if unlocked {
        PromptKind::PairUnlocked { totp_enrolled }
    } else {
        PromptKind::OpenSecurity { locked: true }
    }
}

/// Decide which prompt to show when the local broker is not running: inspect
/// whether an encrypted vault already exists on disk without starting a broker.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn prompt_for_stopped_broker(vault_exists_on_disk: bool) -> PromptKind {
    if vault_exists_on_disk {
        PromptKind::OpenSecurity { locked: true }
    } else {
        PromptKind::Hidden
    }
}

/// Decide which prompt to show on the web client from the public `/api/vault`
/// status reply. Returns `None` on transient error replies so callers retry.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(super) fn prompt_for_web_reply(reply: &VaultReply) -> Option<PromptKind> {
    match reply {
        VaultReply::Remote { endpoint } => Some(PromptKind::RemoteGateway(endpoint.clone())),
        VaultReply::State(state) => Some(if !state.exists {
            PromptKind::Hidden
        } else {
            PromptKind::OpenSecurity {
                locked: !state.unlocked,
            }
        }),
        VaultReply::Locked { .. } => Some(PromptKind::OpenSecurity { locked: true }),
        VaultReply::Error(_) => None,
    }
}

/// Mounted once in [`crate::Shell`]; prompts the user whenever the running
/// gateway has no vault pairing.
#[component]
pub(crate) fn VaultPairingDialog() -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    if crate::terminal_mode() {
        return rsx! {};
    }

    let state = use_context::<State>();
    let overlays = Overlays::listener();

    let unpaired = use_memo(move || unpaired_gateway(state.gateway.read().as_ref()));
    let gateway_busy = use_memo(move || *state.gateway_busy.read());
    let other_modal_open =
        use_memo(move || overlays.is_some_and(Overlays::any_modal_open_reactive));
    let mut dismissed_pid = use_signal(|| None::<u32>);
    let mut checked_pid = use_signal(|| None::<u32>);
    let mut probing_pid = use_signal(|| None::<u32>);
    let mut probe_attempt = use_signal(|| 0_u64);
    let mut probe_episode = use_signal(|| 0_u64);
    let mut kind = use_signal(|| PromptKind::Hidden);
    let mut step_up = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<super::Failure>);
    // Restart/drain refusal scoped to the gateway PID that initiated it, kept
    // separate from transient probe resets so a brief Offline report during
    // `control` -> `refresh` does not wipe the refusal before the dialog reopens.
    let mut restart_error = use_signal(|| None::<(u32, super::Failure)>);
    // When set to the old gateway PID, automatically pair once the restarted
    // (new PID, current build) gateway comes back up.
    let mut pair_after_restart = use_signal(|| None::<u32>);
    let mut restart_request = use_signal(|| 0_u64);
    let code = use_signal(String::new);
    let password = use_signal(String::new);

    #[cfg(not(target_arch = "wasm32"))]
    let session = use_signal(|| match super::placement() {
        super::Placement::Local(root) => Some(Session::open(root)),
        _ => None,
    });
    #[cfg(target_arch = "wasm32")]
    let session = use_signal(|| None::<Session>);

    let start_pair = move |submit_step_up: bool, totp_enrolled: bool| {
        if *busy.peek() {
            return;
        }
        let Some(sess) = session.peek().clone() else {
            return;
        };
        let step_up_req = if submit_step_up {
            if totp_enrolled {
                Some(Request::StepUp {
                    password: None,
                    totp: Some(WireSecret::new(take(code))),
                })
            } else {
                Some(Request::StepUp {
                    password: Some(WireSecret::new(take(password))),
                    totp: None,
                })
            }
        } else {
            None
        };
        busy.set(true);
        error.set(None);
        spawn(async move {
            if let Some(req) = step_up_req {
                match sess.call(req).await {
                    Ok(_) => {}
                    Err(err) if broker_refused(&err, BrokerError::TotpReplayed) => {
                        error.set(Some(failure(
                            "vault_step_up",
                            "That code was already used; enter the next one from your app",
                            &err,
                        )));
                        busy.set(false);
                        return;
                    }
                    Err(err) => {
                        if session_is_locked(&sess).await {
                            step_up.set(false);
                            error.set(None);
                            kind.set(PromptKind::OpenSecurity { locked: true });
                        } else {
                            error.set(Some(failure(
                                "vault_step_up",
                                "Could not confirm it is you",
                                &err,
                            )));
                        }
                        busy.set(false);
                        return;
                    }
                }
            }
            match sess.pair_gateway().await {
                Ok(()) => {
                    step_up.set(false);
                    kind.set(PromptKind::Hidden);
                    busy.set(false);
                    crate::refresh(state).await;
                }
                Err(err) if broker_refused(&err, BrokerError::StepUpRequired) => {
                    // The broker checks step-up before lock state; verify the
                    // vault is still unlocked before asking for a code.
                    if session_is_locked(&sess).await {
                        step_up.set(false);
                        error.set(None);
                        kind.set(PromptKind::OpenSecurity { locked: true });
                    } else {
                        step_up.set(true);
                    }
                    busy.set(false);
                }
                Err(err) => {
                    if session_is_locked(&sess).await {
                        step_up.set(false);
                        error.set(None);
                        kind.set(PromptKind::OpenSecurity { locked: true });
                    } else {
                        error.set(Some(failure(
                            "vault_pair",
                            "The gateway could not be paired",
                            &err,
                        )));
                    }
                    busy.set(false);
                }
            }
        });
    };

    // Reset state when the gateway becomes paired/offline, and probe vault
    // status until it succeeds for the currently observed unpaired gateway PID.
    use_effect(move || {
        let _attempt = probe_attempt();
        let Some(gw) = unpaired() else {
            // While a one-step Restart-and-pair is actively restarting, keep
            // `pair_after_restart` alive until the new gateway appears.
            if gateway_busy.peek().is_none() && pair_after_restart.peek().is_some() {
                pair_after_restart.set(None);
            }
            let next_episode = probe_episode.peek().wrapping_add(1);
            probe_episode.set(next_episode);
            if dismissed_pid.peek().is_some() {
                dismissed_pid.set(None);
            }
            if checked_pid.peek().is_some() {
                checked_pid.set(None);
            }
            if probing_pid.peek().is_some() {
                probing_pid.set(None);
            }
            if *kind.peek() != PromptKind::Hidden {
                kind.set(PromptKind::Hidden);
            }
            if *step_up.peek() {
                step_up.set(false);
            }
            if error.peek().is_some() {
                error.set(None);
            }
            if gateway_busy.peek().is_none() && restart_error.peek().is_some() {
                restart_error.set(None);
            }
            take(code);
            take(password);
            return;
        };

        let pid = gw.pid;
        if restart_error
            .peek()
            .as_ref()
            .is_some_and(|(err_pid, _)| *err_pid != pid)
        {
            restart_error.set(None);
        }
        if *dismissed_pid.peek() == Some(pid)
            || *checked_pid.peek() == Some(pid)
            || *probing_pid.peek() == Some(pid)
        {
            return;
        }
        probing_pid.set(Some(pid));
        let episode = *probe_episode.peek();

        #[cfg(not(target_arch = "wasm32"))]
        match super::placement() {
            super::Placement::Local(root) => {
                let Some(sess) = session.peek().clone() else {
                    probing_pid.set(None);
                    return;
                };
                spawn(async move {
                    match sess.status_if_running().await {
                        Ok(Some(status)) => {
                            if *probe_episode.peek() == episode
                                && unpaired.peek().as_ref().map(|g| g.pid) == Some(pid)
                            {
                                checked_pid.set(Some(pid));
                                kind.set(prompt_for_status(
                                    status.exists,
                                    status.unlocked,
                                    status.totp_enrolled.unwrap_or(false),
                                ));
                                if *probing_pid.peek() == Some(pid) {
                                    probing_pid.set(None);
                                }
                            }
                        }
                        Ok(None) => {
                            // Broker is not running: inspect disk without starting it.
                            let exists = a206_broker::vault_path(&root).exists();
                            if *probe_episode.peek() == episode
                                && unpaired.peek().as_ref().map(|g| g.pid) == Some(pid)
                            {
                                checked_pid.set(Some(pid));
                                kind.set(prompt_for_stopped_broker(exists));
                                if *probing_pid.peek() == Some(pid) {
                                    probing_pid.set(None);
                                }
                            }
                        }
                        Err(_) => {
                            // Transient probe error: retry after a bounded delay.
                            futures_timer::Delay::new(std::time::Duration::from_secs(5)).await;
                            if *probe_episode.peek() != episode {
                                return;
                            }
                            if *probing_pid.peek() == Some(pid) {
                                probing_pid.set(None);
                            }
                            if unpaired.peek().as_ref().map(|g| g.pid) == Some(pid)
                                && *dismissed_pid.peek() != Some(pid)
                            {
                                let next = probe_attempt.peek().wrapping_add(1);
                                probe_attempt.set(next);
                            }
                        }
                    }
                });
            }
            super::Placement::Remote(endpoint) => {
                checked_pid.set(Some(pid));
                probing_pid.set(None);
                kind.set(PromptKind::RemoteGateway(endpoint));
            }
            super::Placement::NoProfile
            | super::Placement::Unreadable(_)
            | super::Placement::Environment(_) => {
                checked_pid.set(Some(pid));
                probing_pid.set(None);
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = &session;
            spawn(async move {
                let reply = crate::web_request::<a206_core::VaultRequest, VaultReply>(
                    "/api/vault",
                    a206_core::VaultRequest::Status,
                )
                .await;
                if *probe_episode.peek() != episode {
                    return;
                }
                if let Ok(reply) = reply
                    && let Some(resolved) = prompt_for_web_reply(&reply)
                {
                    if unpaired.peek().as_ref().map(|g| g.pid) == Some(pid) {
                        checked_pid.set(Some(pid));
                        kind.set(resolved);
                    }
                    if *probing_pid.peek() == Some(pid) {
                        probing_pid.set(None);
                    }
                    return;
                }
                futures_timer::Delay::new(std::time::Duration::from_secs(5)).await;
                if *probe_episode.peek() != episode {
                    return;
                }
                if *probing_pid.peek() == Some(pid) {
                    probing_pid.set(None);
                }
                if unpaired.peek().as_ref().map(|g| g.pid) == Some(pid)
                    && *dismissed_pid.peek() != Some(pid)
                {
                    let next = probe_attempt.peek().wrapping_add(1);
                    probe_attempt.set(next);
                }
            });
        }
    });

    // Complete a one-step Restart-and-pair automatically once the new gateway
    // process is running with the current build and the local vault is unlocked.
    let mut auto_pair = start_pair;
    use_effect(move || {
        let Some(old_pid) = pair_after_restart() else {
            return;
        };
        if gateway_busy().is_some() {
            return;
        }
        let Some(gw) = unpaired() else {
            return;
        };
        if gw.pid != old_pid && !gw.outdated {
            if let PromptKind::PairUnlocked { totp_enrolled } = kind() {
                pair_after_restart.set(None);
                auto_pair(false, totp_enrolled);
            }
        } else if gw.pid == old_pid
            && !gw.pending_restart
            && (error.read().is_some()
                || restart_error.read().is_some()
                || state.error.read().is_some())
        {
            // Restart failed without replacing the gateway: stop waiting.
            pair_after_restart.set(None);
        }
    });

    let current_kind = kind();
    let current_gw = unpaired();
    let restarting = gateway_busy().is_some();
    let open = current_kind != PromptKind::Hidden
        && current_gw.is_some()
        && dismissed_pid() != current_gw.as_ref().map(|g| g.pid)
        && !other_modal_open();

    if !open {
        return rsx! {};
    }
    let Some(gw) = current_gw else {
        return rsx! {};
    };

    let mut dismiss = move || {
        take(code);
        take(password);
        step_up.set(false);
        pair_after_restart.set(None);
        let next_req = restart_request.peek().wrapping_add(1);
        restart_request.set(next_req);
        error.set(None);
        restart_error.set(None);
        dismissed_pid.set(unpaired.peek().as_ref().map(|g| g.pid));
        kind.set(PromptKind::Hidden);
    };

    let displayed_error = error().or_else(|| {
        restart_error()
            .filter(|(err_pid, _)| *err_pid == gw.pid)
            .map(|(_, failure)| failure)
    });

    let mut do_pair = start_pair;
    rsx! {
        VaultPairingModal {
            kind: current_kind,
            gateway: gw,
            step_up: step_up(),
            busy: busy() || restarting,
            restarting,
            error: displayed_error,
            code,
            password,
            on_pair: move |(with_step_up, enrolled)| do_pair(with_step_up, enrolled),
            on_restart: move |(action, auto_pair_after)| {
                if auto_pair_after {
                    pair_after_restart.set(unpaired.peek().as_ref().map(|g| g.pid));
                } else {
                    pair_after_restart.set(None);
                }
                let req_id = restart_request.peek().wrapping_add(1);
                restart_request.set(req_id);
                error.set(None);
                restart_error.set(None);
                crate::control_gateway_with(state, action, move |report| {
                    let current_req = restart_request.try_read().ok().map(|id| *id);
                    let modal_blocked = other_modal_open.try_read().is_ok_and(|open| *open);
                    let dismissed = dismissed_pid.try_read().ok().and_then(|d| *d);
                    let current_gw = state
                        .gateway
                        .try_read()
                        .ok()
                        .and_then(|g| unpaired_gateway(g.as_ref()));
                    let Some(target_pid) =
                        should_absorb_restart_failure(req_id, current_req, modal_blocked, dismissed, current_gw.as_ref())
                    else {
                        return false;
                    };
                    if let Ok(mut pending) = pair_after_restart.try_write() {
                        *pending = None;
                    }
                    if let Ok(mut slot) = restart_error.try_write() {
                        *slot = Some((
                            target_pid,
                            super::Failure {
                                title: gateway_action_error_title(action).into(),
                                report,
                            },
                        ));
                        true
                    } else {
                        false
                    }
                });
            },
            on_open_security: move |()| {
                dismiss();
                if let Some(overlays) = overlays {
                    overlays.open_settings(SettingsSection::Security);
                }
            },
            on_dismiss: move |()| dismiss(),
            on_dismiss_error: move |()| {
                error.set(None);
                restart_error.set(None);
            },
        }
    }
}

async fn session_is_locked(sess: &Session) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match sess.status_if_running().await {
            Ok(Some(status)) => !status.unlocked,
            Ok(None) => true,
            Err(_) => false,
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        matches!(sess.status().await, Ok(status) if !status.unlocked)
    }
}

fn gateway_action_error_title(action: GatewayAction) -> &'static str {
    match action {
        GatewayAction::RestartWhenIdle => "Could not schedule gateway restart",
        GatewayAction::CancelRestart => "Could not cancel gateway restart",
        _ => "Could not restart gateway",
    }
}

/// Returns `Some(pid)` when the pairing dialog should absorb a gateway action
/// failure directly instead of letting it fall back to the shell error banner.
///
/// Evaluated after `refresh(state)` restores the authoritative gateway report,
/// so a transient `Offline` report during a refused `RestartWhenIdle` still
/// routes the refusal to the pairing dialog without waiting for vault re-probe.
fn should_absorb_restart_failure(
    req_id: u64,
    current_req: Option<u64>,
    other_modal_open: bool,
    dismissed_pid: Option<u32>,
    current_gw: Option<&UnpairedGateway>,
) -> Option<u32> {
    if current_req != Some(req_id) || other_modal_open {
        return None;
    }
    let gw = current_gw?;
    if dismissed_pid == Some(gw.pid) {
        return None;
    }
    Some(gw.pid)
}

#[component]
pub(super) fn VaultPairingModal(
    kind: PromptKind,
    gateway: UnpairedGateway,
    step_up: bool,
    busy: bool,
    restarting: bool,
    error: Option<super::Failure>,
    mut code: Signal<String>,
    mut password: Signal<String>,
    on_pair: EventHandler<(bool, bool)>,
    on_restart: EventHandler<(GatewayAction, bool)>,
    on_open_security: EventHandler<()>,
    on_dismiss: EventHandler<()>,
    on_dismiss_error: EventHandler<()>,
) -> Element {
    let mut confirm_now = use_signal(|| false);
    let availability = Availability::enabled_when(!busy);
    let outdated = gateway.outdated;
    let draining = gateway.is_draining();
    let can_auto_pair = matches!(kind, PromptKind::PairUnlocked { .. });
    let gw_build = gateway
        .build
        .as_deref()
        .unwrap_or("an older build (build ID not reported)");

    let (title, description): (&str, String) = if outdated {
        if gateway.remote || matches!(kind, PromptKind::RemoteGateway(_)) {
            (
                "Update remote gateway before pairing",
                format!(
                    "The remote gateway is running {gw_build} (this client is {BUILD_ID}) and is not paired with its vault. Update and restart the remote gateway first, then pair it."
                ),
            )
        } else if gateway.pending_restart {
            (
                "Waiting to restart gateway",
                if gateway.active_work > 0 {
                    if can_auto_pair {
                        format!(
                            "Waiting for {} active task(s) to finish before restarting to {BUILD_ID}. New work is paused; pairing will follow once the new gateway starts.",
                            gateway.active_work
                        )
                    } else {
                        format!(
                            "Waiting for {} active task(s) to finish before restarting to {BUILD_ID}. New work is paused.",
                            gateway.active_work
                        )
                    }
                } else {
                    format!("Background work finished; restarting gateway to {BUILD_ID}…")
                },
            )
        } else if !gateway.accepting_work {
            (
                "Gateway is draining",
                if gateway.active_work > 0 {
                    format!(
                        "New work is paused while {} active task(s) finish, and no restart is currently scheduled. Schedule a restart when idle, restart now, or resume accepting work.",
                        gateway.active_work
                    )
                } else {
                    format!(
                        "New work is paused and no restart is currently scheduled. Restart the gateway to {BUILD_ID} or resume accepting work."
                    )
                },
            )
        } else if can_auto_pair {
            (
                "Restart gateway before pairing",
                format!(
                    "The running gateway ({gw_build}) is older than this client ({BUILD_ID}). Restart it first so you do not have to pair the vault twice."
                ),
            )
        } else {
            (
                "Restart gateway before unlocking",
                format!(
                    "The running gateway ({gw_build}) is older than this client ({BUILD_ID}) and the vault is not paired. Restart the gateway first, then unlock and pair in Security settings."
                ),
            )
        }
    } else {
        match &kind {
            PromptKind::PairUnlocked { .. } => (
                "Pair gateway with vault",
                "The running gateway is not paired with the vault, so it cannot use saved API keys or refresh provider model catalogs.".to_string(),
            ),
            PromptKind::OpenSecurity { locked: true } => (
                "Vault is locked",
                "The running gateway is not paired with the vault because the vault is locked. Unlock the vault to restore API keys and provider catalog refreshes.".to_string(),
            ),
            PromptKind::OpenSecurity { locked: false } => (
                "Pair gateway with vault",
                "The running gateway is not paired with the vault, so it cannot use saved API keys or refresh provider model catalogs. Open Security settings to connect to the vault and pair it.".to_string(),
            ),
            PromptKind::RemoteGateway(_) => (
                "Pair remote gateway with vault",
                "The remote gateway is not paired with its vault, so saved credentials and provider catalog refreshes are unavailable.".to_string(),
            ),
            PromptKind::Hidden => return rsx! {},
        }
    };

    let confirming = confirm_now();

    rsx! {
        Dialog {
            open: true,
            onclose: move |()| {
                if !busy {
                    confirm_now.set(false);
                    on_dismiss.call(());
                }
            },
            size: DialogSize::Md,
            title: rsx! { "{title}" },
            description: rsx! { "{description}" },
            close_label: name!("Dismiss vault pairing prompt"),
            footer: rsx! {
                if outdated && !gateway.remote && !matches!(kind, PromptKind::RemoteGateway(_)) {
                    if draining {
                        Button {
                            variant: ButtonVariant::Ghost,
                            availability: availability.clone(),
                            onclick: move |_| {
                                confirm_now.set(false);
                                on_dismiss.call(());
                            },
                            "Not now"
                        }
                        Button {
                            variant: ButtonVariant::Ghost,
                            availability: availability.clone(),
                            onclick: move |_| {
                                confirm_now.set(false);
                                on_restart.call((GatewayAction::CancelRestart, false));
                            },
                            if gateway.pending_restart {
                                "Cancel restart"
                            } else {
                                "Resume accepting work"
                            }
                        }
                        if gateway.active_work == 0 {
                            Button {
                                variant: if gateway.pending_restart {
                                    ButtonVariant::Secondary
                                } else {
                                    ButtonVariant::Primary
                                },
                                availability: availability.clone(),
                                busy: restarting,
                                onclick: move |_| {
                                    confirm_now.set(false);
                                    on_restart.call((GatewayAction::Restart, can_auto_pair));
                                },
                                if can_auto_pair {
                                    "Restart and pair"
                                } else {
                                    "Restart now"
                                }
                            }
                        } else if confirming {
                            Button {
                                variant: ButtonVariant::Ghost,
                                onclick: move |_| confirm_now.set(false),
                                "Keep waiting"
                            }
                            Button {
                                variant: ButtonVariant::Danger,
                                availability: availability.clone(),
                                busy: restarting,
                                onclick: move |_| {
                                    confirm_now.set(false);
                                    on_restart.call((GatewayAction::Restart, can_auto_pair));
                                },
                                if can_auto_pair {
                                    "Confirm restart and pair (interrupts work)"
                                } else {
                                    "Confirm restart (interrupts work)"
                                }
                            }
                        } else {
                            Button {
                                variant: ButtonVariant::Secondary,
                                availability: availability.clone(),
                                onclick: move |_| confirm_now.set(true),
                                if can_auto_pair {
                                    "Restart now and pair"
                                } else {
                                    "Restart now"
                                }
                            }
                        }
                        if !gateway.pending_restart && gateway.active_work > 0 {
                            Button {
                                variant: ButtonVariant::Primary,
                                availability: availability.clone(),
                                busy: restarting,
                                onclick: move |_| {
                                    confirm_now.set(false);
                                    on_restart.call((GatewayAction::RestartWhenIdle, can_auto_pair));
                                },
                                "Restart when idle"
                            }
                        }
                    } else if gateway.active_work > 0 {
                        Button {
                            variant: ButtonVariant::Ghost,
                            availability: availability.clone(),
                            onclick: move |_| {
                                confirm_now.set(false);
                                on_dismiss.call(());
                            },
                            "Not now"
                        }
                        if confirming {
                            Button {
                                variant: ButtonVariant::Ghost,
                                onclick: move |_| confirm_now.set(false),
                                "Keep waiting"
                            }
                            Button {
                                variant: ButtonVariant::Danger,
                                availability: availability.clone(),
                                busy: restarting,
                                onclick: move |_| {
                                    confirm_now.set(false);
                                    on_restart.call((GatewayAction::Restart, can_auto_pair));
                                },
                                if can_auto_pair {
                                    "Confirm restart and pair (interrupts work)"
                                } else {
                                    "Confirm restart (interrupts work)"
                                }
                            }
                        } else {
                            Button {
                                variant: ButtonVariant::Secondary,
                                availability: availability.clone(),
                                onclick: move |_| confirm_now.set(true),
                                if can_auto_pair {
                                    "Restart now and pair"
                                } else {
                                    "Restart now"
                                }
                            }
                        }
                        Button {
                            variant: ButtonVariant::Primary,
                            availability: availability.clone(),
                            busy: restarting,
                            onclick: move |_| {
                                confirm_now.set(false);
                                on_restart.call((GatewayAction::RestartWhenIdle, can_auto_pair));
                            },
                            "Restart when idle"
                        }
                    } else {
                        Button {
                            variant: ButtonVariant::Secondary,
                            availability: availability.clone(),
                            onclick: move |_| {
                                confirm_now.set(false);
                                on_dismiss.call(());
                            },
                            "Not now"
                        }
                        Button {
                            variant: ButtonVariant::Primary,
                            availability: availability.clone(),
                            busy: restarting,
                            onclick: move |_| {
                                confirm_now.set(false);
                                on_restart.call((GatewayAction::RestartWhenIdle, can_auto_pair));
                            },
                            if restarting {
                                "Restarting…"
                            } else if can_auto_pair {
                                "Restart and pair"
                            } else {
                                "Restart gateway"
                            }
                        }
                    }
                } else {
                    match &kind {
                        PromptKind::PairUnlocked { totp_enrolled } => {
                            let enrolled = *totp_enrolled;
                            rsx! {
                                Button {
                                    variant: ButtonVariant::Secondary,
                                    availability: availability.clone(),
                                    onclick: move |_| on_dismiss.call(()),
                                    "Not now"
                                }
                                Button {
                                    variant: ButtonVariant::Primary,
                                    availability: availability.clone(),
                                    busy,
                                    onclick: move |_| on_pair.call((step_up, enrolled)),
                                    if step_up { "Verify and pair" } else { "Pair gateway" }
                                }
                            }
                        }
                        PromptKind::OpenSecurity { .. } => rsx! {
                            Button {
                                variant: ButtonVariant::Secondary,
                                onclick: move |_| on_dismiss.call(()),
                                "Not now"
                            }
                            Button {
                                variant: ButtonVariant::Primary,
                                onclick: move |_| on_open_security.call(()),
                                "Open Security settings"
                            }
                        },
                        PromptKind::RemoteGateway(_) => rsx! {
                            Button {
                                variant: ButtonVariant::Primary,
                                onclick: move |_| on_dismiss.call(()),
                                "Dismiss"
                            }
                        },
                        PromptKind::Hidden => rsx! {},
                    }
                }
            },
            Stack {
                if let Some(failure) = error {
                    ErrorNotice {
                        report: failure.report,
                        title: failure.title,
                        dismiss: move |()| on_dismiss_error.call(()),
                    }
                }
                if outdated && gateway.active_work > 0 && !gateway.remote && !draining {
                    Text {
                        tone: TextTone::Muted,
                        "{gateway.active_work} active background task(s) are running. Choose Restart when idle to avoid interrupting them."
                    }
                }
                match &kind {
                    PromptKind::PairUnlocked { totp_enrolled } if !outdated && step_up => {
                        if *totp_enrolled {
                            rsx! {
                                Field {
                                    label: rsx! { "Authenticator code" },
                                    hint: rsx! { "Enter a current code from your authenticator app to authorize pairing." },
                                    Input {
                                        r#type: InputType::Text,
                                        value: ReadSignal::from(code),
                                        availability: availability.clone(),
                                        oninput: move |v| code.set(v),
                                        autocomplete: "one-time-code",
                                    }
                                }
                            }
                        } else {
                            rsx! {
                                Field {
                                    label: rsx! { "Vault password" },
                                    hint: rsx! { "Re-enter your vault password to authorize pairing." },
                                    Input {
                                        r#type: InputType::Password,
                                        value: ReadSignal::from(password),
                                        availability: availability.clone(),
                                        oninput: move |v| password.set(v),
                                        autocomplete: "current-password",
                                    }
                                }
                            }
                        }
                    }
                    PromptKind::RemoteGateway(endpoint) => rsx! {
                        Text {
                            tone: TextTone::Muted,
                            if outdated {
                                "Update and restart the agent206 gateway on {endpoint}, then run `agent206 vault pair` on that host."
                            } else {
                                "Run `agent206 vault pair` on {endpoint} to restore credential access for this gateway."
                            }
                        }
                    },
                    _ => rsx! {},
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{ErrorKind, ErrorReport, GatewayInfo, GatewayPhase, GatewayReport, VaultState};

    fn report(
        phase: GatewayPhase,
        pid: u32,
        vault_paired: Option<bool>,
        build: Option<&str>,
    ) -> GatewayReport {
        GatewayReport::new(
            "Local · /tmp/a206".into(),
            phase,
            Some(GatewayInfo {
                pid,
                version: "0.1.0".into(),
                protocol: 1,
                uptime_seconds: 10,
                data_dir: "/tmp/a206".into(),
                active_runs: 0,
                active_downloads: 0,
                accepting_work: Some(true),
                vault_paired,
                tool_defaults: true,
                build: build.map(str::to_owned),
                active_background: 0,
                identity: None,
                model_sources: true,
                executable_replaced: false,
                pushes: false,
            }),
            None,
        )
    }

    fn current_gw() -> UnpairedGateway {
        UnpairedGateway {
            pid: 42,
            outdated: false,
            active_work: 0,
            pending_restart: false,
            accepting_work: true,
            remote: false,
            build: Some(BUILD_ID.into()),
        }
    }

    #[test]
    fn unpaired_gateway_only_triggers_for_running_unpaired_gateway_and_flags_outdated() {
        assert_eq!(unpaired_gateway(None), None);
        assert_eq!(
            unpaired_gateway(Some(&report(
                GatewayPhase::Stopped,
                10,
                Some(false),
                Some(BUILD_ID)
            ))),
            None
        );
        assert_eq!(
            unpaired_gateway(Some(&report(
                GatewayPhase::Running,
                10,
                Some(true),
                Some(BUILD_ID)
            ))),
            None
        );
        assert_eq!(
            unpaired_gateway(Some(&report(
                GatewayPhase::Running,
                10,
                None,
                Some(BUILD_ID)
            ))),
            None
        );

        let current = unpaired_gateway(Some(&report(
            GatewayPhase::Running,
            42,
            Some(false),
            Some(BUILD_ID),
        )))
        .expect("current unpaired gateway");
        assert_eq!(current.pid, 42);
        assert!(!current.outdated);
        assert!(!current.remote);

        let old = unpaired_gateway(Some(&report(
            GatewayPhase::Running,
            43,
            Some(false),
            Some("older-build"),
        )))
        .expect("outdated unpaired gateway");
        assert_eq!(old.pid, 43);
        assert!(old.outdated);
    }

    #[test]
    fn prompt_for_status_and_stopped_broker_respect_vault_existence() {
        assert_eq!(prompt_for_status(false, false, false), PromptKind::Hidden);
        assert_eq!(
            prompt_for_status(true, false, true),
            PromptKind::OpenSecurity { locked: true }
        );
        assert_eq!(
            prompt_for_status(true, true, true),
            PromptKind::PairUnlocked {
                totp_enrolled: true
            }
        );
        assert_eq!(prompt_for_stopped_broker(false), PromptKind::Hidden);
        assert_eq!(
            prompt_for_stopped_broker(true),
            PromptKind::OpenSecurity { locked: true }
        );
    }

    #[test]
    fn prompt_for_web_reply_handles_local_remote_and_errors() {
        assert_eq!(
            prompt_for_web_reply(&VaultReply::Remote {
                endpoint: "ssh-host".into()
            }),
            Some(PromptKind::RemoteGateway("ssh-host".into()))
        );
        assert_eq!(
            prompt_for_web_reply(&VaultReply::State(VaultState {
                broker_running: false,
                exists: false,
                unlocked: false,
                totp_enrolled: None,
                agent_access: None,
                gateway_paired: None,
            })),
            Some(PromptKind::Hidden)
        );
        assert_eq!(
            prompt_for_web_reply(&VaultReply::State(VaultState {
                broker_running: false,
                exists: true,
                unlocked: false,
                totp_enrolled: None,
                agent_access: None,
                gateway_paired: None,
            })),
            Some(PromptKind::OpenSecurity { locked: true })
        );
        assert_eq!(
            prompt_for_web_reply(&VaultReply::State(VaultState {
                broker_running: true,
                exists: true,
                unlocked: true,
                totp_enrolled: Some(true),
                agent_access: Some(true),
                gateway_paired: Some(false),
            })),
            Some(PromptKind::OpenSecurity { locked: false })
        );
        assert_eq!(
            prompt_for_web_reply(&VaultReply::Error(ErrorReport::new(
                ErrorKind::Unavailable,
                "busy"
            ))),
            None
        );
    }

    #[test]
    fn pairing_prompt_reappears_reactively_after_settings_closes() {
        use crate::overlays::{DialogBusy, Open};

        #[component]
        fn Host() -> Element {
            let busy = DialogBusy::new();
            let open = Open {
                appearance: use_signal(|| false),
                settings: use_signal(|| Some(SettingsSection::Gateway)),
                pending: use_signal(|| None),
                busy,
            };
            let tasks = use_context_provider(crate::tasks::Tasks::new);
            let details = crate::conversation::Details::use_new();
            let mode_prompts = use_signal(|| false);
            let palette = use_signal(|| false);
            let overlays = use_context_provider(|| {
                Overlays::new(open, mode_prompts, busy, palette, tasks, details)
            });
            let other_modal_open = use_memo(move || overlays.any_modal_open_reactive());
            let code = use_signal(String::new);
            let password = use_signal(String::new);
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    if !other_modal_open() {
                        VaultPairingModal {
                            kind: PromptKind::PairUnlocked { totp_enrolled: false },
                            gateway: current_gw(),
                            step_up: false,
                            busy: false,
                            restarting: false,
                            error: None,
                            code,
                            password,
                            on_pair: |_| {},
                            on_restart: |_| {},
                            on_open_security: |_| {},
                            on_dismiss: |_| {},
                            on_dismiss_error: |_| {},
                        }
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(Host);
        dom.rebuild_in_place();
        assert!(!dioxus_ssr::render(&dom).contains("Pair gateway with vault"));

        let mut overlays = None;
        for raw in 0..32 {
            if let Some(found) = dom.in_scope(ScopeId(raw), try_consume_context::<Overlays>) {
                overlays = Some(found);
                break;
            }
        }
        let overlays = overlays.expect("Host provided Overlays");
        dom.in_scope(ScopeId::ROOT, || overlays.close_settings());
        dom.render_immediate(&mut dioxus_core::NoOpMutations);
        assert!(dioxus_ssr::render(&dom).contains("Pair gateway with vault"));
    }

    #[test]
    fn pairing_modal_prompts_restart_before_pairing_when_gateway_is_outdated() {
        #[component]
        fn Host(kind: PromptKind, gateway: UnpairedGateway, step_up: bool) -> Element {
            let code = use_signal(String::new);
            let password = use_signal(String::new);
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    VaultPairingModal {
                        kind,
                        gateway,
                        step_up,
                        busy: false,
                        restarting: false,
                        error: None,
                        code,
                        password,
                        on_pair: |_| {},
                        on_restart: |_| {},
                        on_open_security: |_| {},
                        on_dismiss: |_| {},
                        on_dismiss_error: |_| {},
                    }
                }
            }
        }

        let render = |kind: PromptKind, gateway: UnpairedGateway, step_up: bool| {
            let mut dom = VirtualDom::new_with_props(
                Host,
                HostProps {
                    kind,
                    gateway,
                    step_up,
                },
            );
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };

        // Outdated + unlocked + idle -> one-step "Restart and pair".
        let outdated_idle = UnpairedGateway {
            outdated: true,
            build: Some("old-build".into()),
            ..current_gw()
        };
        let html = render(
            PromptKind::PairUnlocked {
                totp_enrolled: true,
            },
            outdated_idle.clone(),
            false,
        );
        assert!(html.contains("Restart gateway before pairing"));
        assert!(html.contains("Restart and pair"));
        assert!(!html.contains(">Pair gateway<"));

        // Outdated + unlocked + active work -> "Restart when idle" + "Restart now and pair".
        let outdated_busy = UnpairedGateway {
            active_work: 2,
            ..outdated_idle.clone()
        };
        let html_busy = render(
            PromptKind::PairUnlocked {
                totp_enrolled: false,
            },
            outdated_busy,
            false,
        );
        assert!(html_busy.contains("Restart when idle"));
        assert!(html_busy.contains("Restart now and pair"));

        // Outdated + locked -> "Restart gateway" before unlocking.
        let html_locked = render(
            PromptKind::OpenSecurity { locked: true },
            outdated_idle,
            false,
        );
        assert!(html_locked.contains("Restart gateway before unlocking"));
        assert!(html_locked.contains("Restart gateway"));

        // Outdated + remote -> host-side update + restart + pair guidance.
        let outdated_remote = UnpairedGateway {
            outdated: true,
            remote: true,
            build: Some("old-build".into()),
            ..current_gw()
        };
        let html_remote = render(
            PromptKind::RemoteGateway("box.example".into()),
            outdated_remote,
            false,
        );
        assert!(html_remote.contains("Update remote gateway before pairing"));
        assert!(html_remote.contains("box.example"));

        // Current build + unlocked -> standard "Pair gateway" and step-up.
        let unlocked = render(
            PromptKind::PairUnlocked {
                totp_enrolled: true,
            },
            current_gw(),
            false,
        );
        assert!(unlocked.contains("Pair gateway with vault"));
        assert!(unlocked.contains("Pair gateway"));

        let step_up_html = render(
            PromptKind::PairUnlocked {
                totp_enrolled: true,
            },
            current_gw(),
            true,
        );
        assert!(step_up_html.contains("Authenticator code"));
        assert!(step_up_html.contains("Verify and pair"));
    }

    #[test]
    fn unpaired_gateway_separates_pending_restart_from_draining_admission() {
        let mut draining_unscheduled =
            report(GatewayPhase::Running, 51, Some(false), Some("older-build"));
        if let Some(info) = draining_unscheduled.info.as_mut() {
            info.accepting_work = Some(false);
            info.active_downloads = 1;
        }
        let gw = unpaired_gateway(Some(&draining_unscheduled)).expect("draining gateway");
        assert!(!gw.pending_restart);
        assert!(!gw.accepting_work);
        assert!(gw.is_draining());
        assert_eq!(gw.active_work, 1);

        let mut scheduled = draining_unscheduled.clone();
        scheduled.pending_restart = true;
        let gw_scheduled = unpaired_gateway(Some(&scheduled)).expect("scheduled gateway");
        assert!(gw_scheduled.pending_restart);
        assert!(!gw_scheduled.accepting_work);
        assert!(gw_scheduled.is_draining());
    }

    #[test]
    fn pairing_modal_offers_recovery_actions_when_draining_without_scheduled_restart_and_shows_errors()
     {
        #[component]
        fn Host(
            kind: PromptKind,
            gateway: UnpairedGateway,
            error: Option<super::super::Failure>,
        ) -> Element {
            let code = use_signal(String::new);
            let password = use_signal(String::new);
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    VaultPairingModal {
                        kind,
                        gateway,
                        step_up: false,
                        busy: false,
                        restarting: false,
                        error,
                        code,
                        password,
                        on_pair: |_| {},
                        on_restart: |_| {},
                        on_open_security: |_| {},
                        on_dismiss: |_| {},
                        on_dismiss_error: |_| {},
                    }
                }
            }
        }

        let render = |gateway: UnpairedGateway, error: Option<super::super::Failure>| -> String {
            let mut dom = VirtualDom::new_with_props(
                Host,
                HostProps {
                    kind: PromptKind::PairUnlocked {
                        totp_enrolled: false,
                    },
                    gateway,
                    error,
                },
            );
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };

        // Reopened client mid-drain with active work and no scheduled restart:
        // must offer Restart when idle, Restart now and pair, and Resume accepting work.
        let unscheduled_busy = UnpairedGateway {
            outdated: true,
            active_work: 1,
            pending_restart: false,
            accepting_work: false,
            build: Some("old-build".into()),
            ..current_gw()
        };
        let html = render(unscheduled_busy, None);
        assert!(html.contains("Gateway is draining"));
        assert!(html.contains("Restart when idle"));
        assert!(html.contains("Restart now and pair"));
        assert!(html.contains("Resume accepting work"));
        assert!(!html.contains("Confirm restart"));

        // Reopened client mid-drain after work finished: offers immediate Restart and pair + Resume.
        let unscheduled_idle = UnpairedGateway {
            outdated: true,
            active_work: 0,
            pending_restart: false,
            accepting_work: false,
            build: Some("old-build".into()),
            ..current_gw()
        };
        let html_idle = render(unscheduled_idle, None);
        assert!(html_idle.contains("Gateway is draining"));
        assert!(html_idle.contains("Restart and pair"));
        assert!(html_idle.contains("Resume accepting work"));

        // Active scheduled restart shows Waiting to restart gateway + Cancel restart.
        let scheduled_busy = UnpairedGateway {
            outdated: true,
            active_work: 2,
            pending_restart: true,
            accepting_work: false,
            build: Some("old-build".into()),
            ..current_gw()
        };
        let html_scheduled = render(scheduled_busy, None);
        assert!(html_scheduled.contains("Waiting to restart gateway"));
        assert!(html_scheduled.contains("Cancel restart"));
        assert!(!html_scheduled.contains("Resume accepting work"));

        // Structured restart failure renders inside the pairing dialog.
        let failure = super::super::Failure {
            title: gateway_action_error_title(GatewayAction::RestartWhenIdle).into(),
            report: ErrorReport::new(
                ErrorKind::Conflict,
                "gateway does not support draining while work is active",
            ),
        };
        let html_err = render(
            UnpairedGateway {
                outdated: true,
                active_work: 1,
                build: Some("old-build".into()),
                ..current_gw()
            },
            Some(failure),
        );
        assert!(html_err.contains("Could not schedule gateway restart"));
        assert!(html_err.contains("gateway does not support draining while work is active"));
    }

    #[test]
    fn restart_failure_routes_to_pairing_dialog_only_when_request_is_active_and_gateway_unpaired() {
        let gw = UnpairedGateway {
            pid: 77,
            outdated: true,
            active_work: 1,
            build: Some("old-build".into()),
            ..current_gw()
        };

        // Active request on a still-running unpaired gateway -> dialog absorbs it.
        assert_eq!(
            should_absorb_restart_failure(3, Some(3), false, None, Some(&gw)),
            Some(77)
        );
        // Gateway is no longer running/unpaired after refresh -> shell banner keeps it.
        assert_eq!(
            should_absorb_restart_failure(3, Some(3), false, None, None),
            None
        );
        // Dialog was dismissed or superseded -> shell banner keeps it.
        assert_eq!(
            should_absorb_restart_failure(3, Some(4), false, None, Some(&gw)),
            None
        );
        assert_eq!(
            should_absorb_restart_failure(3, Some(3), false, Some(77), Some(&gw)),
            None
        );
        // Another modal (e.g. Settings) is open over the workspace -> shell/Settings shows it.
        assert_eq!(
            should_absorb_restart_failure(3, Some(3), true, None, Some(&gw)),
            None
        );
    }
}
