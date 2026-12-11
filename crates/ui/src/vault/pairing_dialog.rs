//! Proactive popup dialog when the running gateway is not paired with the vault.
//!
//! Without a vault pairing the gateway cannot use saved provider credentials or
//! refresh provider model catalogs. This component watches only `State::gateway`
//! and sibling overlay visibility via focused memos (never `State::data`), so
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
use a206_core::{GatewayPhase, GatewayReport, VaultReply};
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

/// Returns the running gateway's PID when it explicitly reports `vault_paired == Some(false)`.
pub(super) fn unpaired_gateway_pid(report: Option<&GatewayReport>) -> Option<u32> {
    let report = report?;
    if report.phase != GatewayPhase::Running {
        return None;
    }
    let info = report.info.as_ref()?;
    (info.vault_paired == Some(false)).then_some(info.pid)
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

    let unpaired_pid = use_memo(move || unpaired_gateway_pid(state.gateway.read().as_ref()));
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
    let code = use_signal(String::new);
    let password = use_signal(String::new);

    #[cfg(not(target_arch = "wasm32"))]
    let session = use_signal(|| match super::placement() {
        super::Placement::Local(root) => Some(Session::open(root)),
        _ => None,
    });
    #[cfg(target_arch = "wasm32")]
    let session = use_signal(|| None::<Session>);

    // Reset state when the gateway becomes paired/offline, and probe vault
    // status until it succeeds for the currently observed unpaired gateway PID.
    use_effect(move || {
        let _attempt = probe_attempt();
        let Some(pid) = unpaired_pid() else {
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
            take(code);
            take(password);
            return;
        };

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
                            if *probe_episode.peek() == episode && *unpaired_pid.peek() == Some(pid)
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
                            if *probe_episode.peek() == episode && *unpaired_pid.peek() == Some(pid)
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
                            if *unpaired_pid.peek() == Some(pid)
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
            super::Placement::NoProfile | super::Placement::Unreadable(_) => {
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
                    if *unpaired_pid.peek() == Some(pid) {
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
                if *unpaired_pid.peek() == Some(pid) && *dismissed_pid.peek() != Some(pid) {
                    let next = probe_attempt.peek().wrapping_add(1);
                    probe_attempt.set(next);
                }
            });
        }
    });

    let current_kind = kind();
    let open = current_kind != PromptKind::Hidden
        && unpaired_pid().is_some()
        && dismissed_pid() != unpaired_pid()
        && !other_modal_open();

    if !open {
        return rsx! {};
    }

    let mut dismiss = move || {
        take(code);
        take(password);
        step_up.set(false);
        error.set(None);
        dismissed_pid.set(*unpaired_pid.peek());
        kind.set(PromptKind::Hidden);
    };

    let mut do_pair = move |submit_step_up: bool, totp_enrolled: bool| {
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

    rsx! {
        VaultPairingModal {
            kind: current_kind,
            step_up: step_up(),
            busy: busy(),
            error: error(),
            code,
            password,
            on_pair: move |(with_step_up, enrolled)| do_pair(with_step_up, enrolled),
            on_open_security: move |()| {
                dismiss();
                if let Some(overlays) = overlays {
                    overlays.open_settings(SettingsSection::Security);
                }
            },
            on_dismiss: move |()| dismiss(),
            on_dismiss_error: move |()| error.set(None),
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

#[component]
pub(super) fn VaultPairingModal(
    kind: PromptKind,
    step_up: bool,
    busy: bool,
    error: Option<super::Failure>,
    mut code: Signal<String>,
    mut password: Signal<String>,
    on_pair: EventHandler<(bool, bool)>,
    on_open_security: EventHandler<()>,
    on_dismiss: EventHandler<()>,
    on_dismiss_error: EventHandler<()>,
) -> Element {
    let availability = Availability::enabled_when(!busy);
    let (title, description) = match &kind {
        PromptKind::PairUnlocked { .. } => (
            "Pair gateway with vault",
            "The running gateway is not paired with the vault, so it cannot use saved API keys or refresh provider model catalogs.",
        ),
        PromptKind::OpenSecurity { locked: true } => (
            "Vault is locked",
            "The running gateway is not paired with the vault because the vault is locked. Unlock the vault to restore API keys and provider catalog refreshes.",
        ),
        PromptKind::OpenSecurity { locked: false } => (
            "Pair gateway with vault",
            "The running gateway is not paired with the vault, so it cannot use saved API keys or refresh provider model catalogs. Open Security settings to connect to the vault and pair it.",
        ),
        PromptKind::RemoteGateway(_) => (
            "Pair remote gateway with vault",
            "The remote gateway is not paired with its vault, so saved credentials and provider catalog refreshes are unavailable.",
        ),
        PromptKind::Hidden => return rsx! {},
    };

    rsx! {
        Dialog {
            open: true,
            onclose: move |()| {
                if !busy {
                    on_dismiss.call(());
                }
            },
            size: DialogSize::Md,
            title: rsx! { "{title}" },
            description: rsx! { "{description}" },
            close_label: name!("Dismiss vault pairing prompt"),
            footer: rsx! {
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
            },
            Stack {
                if let Some(failure) = error {
                    ErrorNotice {
                        report: failure.report,
                        title: failure.title,
                        dismiss: move |()| on_dismiss_error.call(()),
                    }
                }
                match &kind {
                    PromptKind::PairUnlocked { totp_enrolled } if step_up => {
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
                            "Run `agent206 vault pair` on {endpoint} to restore credential access for this gateway."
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

    fn report(phase: GatewayPhase, pid: u32, vault_paired: Option<bool>) -> GatewayReport {
        GatewayReport::new(
            "local".into(),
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
                build: Some("test".into()),
                active_background: 0,
            }),
            None,
        )
    }

    #[test]
    fn unpaired_gateway_pid_only_triggers_for_running_unpaired_gateway() {
        assert_eq!(unpaired_gateway_pid(None), None);
        assert_eq!(
            unpaired_gateway_pid(Some(&report(GatewayPhase::Stopped, 10, Some(false)))),
            None
        );
        assert_eq!(
            unpaired_gateway_pid(Some(&report(GatewayPhase::Running, 10, Some(true)))),
            None
        );
        assert_eq!(
            unpaired_gateway_pid(Some(&report(GatewayPhase::Running, 10, None))),
            None
        );
        assert_eq!(
            unpaired_gateway_pid(Some(&report(GatewayPhase::Running, 42, Some(false)))),
            Some(42)
        );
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
                            step_up: false,
                            busy: false,
                            error: None,
                            code,
                            password,
                            on_pair: |_| {},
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
        // While Settings is open, the pairing prompt stays suppressed.
        assert!(!dioxus_ssr::render(&dom).contains("Pair gateway with vault"));

        // Closing Settings reactively reveals the pairing prompt.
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
    fn pairing_modal_renders_unlocked_step_up_locked_and_remote_states() {
        #[component]
        fn Host(kind: PromptKind, step_up: bool) -> Element {
            let code = use_signal(String::new);
            let password = use_signal(String::new);
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    VaultPairingModal {
                        kind,
                        step_up,
                        busy: false,
                        error: None,
                        code,
                        password,
                        on_pair: |_| {},
                        on_open_security: |_| {},
                        on_dismiss: |_| {},
                        on_dismiss_error: |_| {},
                    }
                }
            }
        }

        let render = |kind: PromptKind, step_up: bool| {
            let mut dom = VirtualDom::new_with_props(Host, HostProps { kind, step_up });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };

        let unlocked = render(
            PromptKind::PairUnlocked {
                totp_enrolled: true,
            },
            false,
        );
        assert!(unlocked.contains("Pair gateway with vault"));
        assert!(unlocked.contains("Pair gateway"));

        let step_up_html = render(
            PromptKind::PairUnlocked {
                totp_enrolled: true,
            },
            true,
        );
        assert!(step_up_html.contains("Authenticator code"));
        assert!(step_up_html.contains("Verify and pair"));

        let locked = render(PromptKind::OpenSecurity { locked: true }, false);
        assert!(locked.contains("Vault is locked"));
        assert!(locked.contains("Open Security settings"));

        let remote = render(PromptKind::RemoteGateway("box.example".into()), false);
        assert!(remote.contains("Pair remote gateway with vault"));
        assert!(remote.contains("box.example"));
    }
}
