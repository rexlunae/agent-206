//! The persistent route layout: the navigation sidebar beside notices and
//! the page outlet. Each page brings its own title bar; the shell adds no bar
//! above or below it. Navigation does not restart the gateway connection or
//! its polling.
use crate::{
    State,
    client::{refresh, setup_required},
    conversation, empty_snapshot,
    error::ErrorNotice,
    overlays, palette,
    route::Route,
    settings,
    state::{preloaded, theme_from},
};
use fc_dioxus::prelude::*;
mod page;
mod sidebar;
pub(crate) use page::{PageColumn, PageFrame, View};
pub(crate) use sidebar::NavWidths;
use sidebar::Sidebar;

/// The shell's [`State`], provided to every page, starting from a test's
/// preloaded snapshot when there is one.
fn use_state_provider() -> State {
    let preloaded = preloaded();
    let shown = preloaded.is_some();
    let data = use_signal(|| preloaded.unwrap_or_else(empty_snapshot));
    let state = State {
        data,
        status: use_signal(String::new),
        error: use_signal(|| None),
        outage: use_signal(|| None),
        connected: use_signal(|| shown),
        gateway: use_signal(|| None),
        gateway_busy: use_signal(|| None),
        gateway_generation: use_signal(|| 0),
        loaded: use_signal(|| shown),
        theme: use_context::<Signal<ThemeChoice>>(),
        appearance: use_context::<overlays::Open>().appearance,
        setup: use_signal(setup_required),
        #[cfg(target_arch = "wasm32")]
        sign_in: use_signal(|| false),
        navigator: navigator(),
    };
    use_context_provider(|| state);
    use_context_provider(conversation::Drafts::new);
    let details = conversation::Details::use_new();
    use_context_provider(|| details);
    state
}

/// Polls the gateway every two seconds once one is chosen (and, on the web,
/// once this browser may use it), applying each gateway's theme with its
/// first snapshot. A test's preloaded snapshot stands in for the gateway,
/// which is then never polled.
fn use_polling(state: State) {
    let mut theme = state.theme;
    let stand_in = use_hook(crate::state::gateway_stand_in);
    use_future(move || async move {
        if stand_in {
            return;
        }
        // The web bridge may not have a gateway yet; it is asked once this
        // browser may use it, before any gateway is polled.
        #[cfg(target_arch = "wasm32")]
        let mut asked = false;
        let mut themed = false;
        let mut applied = None;
        loop {
            #[cfg(target_arch = "wasm32")]
            let signing_in = {
                crate::sign_in::detect().await;
                let mut sign_in = state.sign_in;
                if crate::sign_in::required() && !*sign_in.peek() {
                    sign_in.set(true);
                }
                let signing_in = *sign_in.peek();
                // If the bridge cannot be asked, polling reports why, and it
                // is asked again next time.
                if !signing_in
                    && !asked
                    && let Ok(status) = crate::setup::status().await
                {
                    asked = true;
                    if status.required() {
                        let mut setup = state.setup;
                        setup.set(true);
                    }
                }
                signing_in
            };
            #[cfg(not(target_arch = "wasm32"))]
            let signing_in = false;
            // Never poll (or launch) a gateway before the user has chosen one.
            if !signing_in && !*state.setup.peek() {
                refresh(state).await;
                // Apply each gateway's theme once its first snapshot arrives
                // (switching gateways resets `loaded`).
                // and again whenever the saved theme changes, such as by an
                // agent (APP-010). The picker shows its choice at once and
                // saves it; its unchanged snapshot meanwhile leaves it alone.
                let loaded = *state.loaded.peek();
                let saved = saved_theme(&state.data.peek().settings);
                if loaded && (!themed || applied.as_ref() != Some(&saved)) {
                    theme.set(theme_from(&state.data.peek().settings));
                    applied = Some(saved);
                }
                themed = loaded;
            } else {
                // Whatever is chosen next gets its own theme on its first snapshot.
                themed = false;
                applied = None;
            }
            futures_timer::Delay::new(std::time::Duration::from_secs(2)).await;
        }
    });
}

/// The theme fields of `settings`, to notice when a save changed them.
fn saved_theme(settings: &a206_core::Settings) -> [Option<String>; 4] {
    [
        Some(settings.theme_design.clone()),
        settings.theme_palette.clone(),
        Some(settings.theme_scheme.clone()),
        Some(settings.theme_contrast.clone()),
    ]
}

#[component]
pub(crate) fn Shell() -> Element {
    let state = use_state_provider();
    use_polling(state);
    // The sign-in screen replaces the workspace until this browser signs in.
    #[cfg(target_arch = "wasm32")]
    let signing_in = (state.sign_in)();
    #[cfg(not(target_arch = "wasm32"))]
    let signing_in = false;
    let setup = (state.setup)();
    // Shared, so the conversation list can offer the palette as Search.
    let palette::Open(mut palette) = use_context_provider(|| palette::Open(Signal::new(false)));
    let tasks = use_context_provider(crate::tasks::Tasks::new);
    let details = use_context::<conversation::Details>();
    let open = use_context::<overlays::Open>();
    let busy = use_context_provider(|| open.busy);
    let mode_prompts = use_signal(|| false);
    let opened = crate::tickets::Opened::use_new();
    use_context_provider(|| opened);
    let overlays = use_context_provider(|| {
        overlays::Overlays::new(open, mode_prompts, busy, palette, tasks, details)
            .with_ticket(opened.0)
    });
    // Keep native desktop secondary windows synchronized with the latest
    // snapshot and gateway lifecycle report, and handle cross-window events.
    let native_windows = use_hook(crate::desktop_windows::secondary);
    use_effect(move || {
        if native_windows {
            crate::desktop_windows::sync_main(crate::desktop_windows::MainSync {
                snapshot: state.data.read().clone(),
                gateway: state.gateway.read().clone(),
                connected: (state.connected)(),
                outage: state.outage.read().clone(),
                gateway_busy: *state.gateway_busy.read(),
                gateway_generation: (state.gateway_generation)(),
            });
        }
    });
    #[cfg(feature = "desktop")]
    use_future(move || async move {
        if !native_windows {
            return;
        }
        let Some(mut rx) = crate::desktop_windows::take_events_rx() else {
            return;
        };
        while let Some(event) = rx.recv().await {
            match event {
                crate::desktop_windows::WindowEvent::Closed(kind) => match kind {
                    crate::desktop_windows::WindowKind::Settings => overlays.close_settings(),
                    crate::desktop_windows::WindowKind::Appearance => {
                        let mut slot = open.appearance;
                        slot.set(false);
                    }
                    crate::desktop_windows::WindowKind::ModePrompts => {
                        let mut slot = mode_prompts;
                        slot.set(false);
                    }
                },
                crate::desktop_windows::WindowEvent::OpenAppearance => overlays.open_appearance(),
                crate::desktop_windows::WindowEvent::OpenModePrompts => {
                    overlays.open_mode_prompts();
                }
                crate::desktop_windows::WindowEvent::OpenTask(task) => overlays.open_task(task),
                crate::desktop_windows::WindowEvent::OpenSetup => {
                    overlays.close_all();
                    let mut slot = state.setup;
                    slot.set(true);
                }
                crate::desktop_windows::WindowEvent::StartChat { provider, model } => {
                    overlays.close_settings();
                    crate::client::start_chat_with_provider(state, provider, model);
                }
                crate::desktop_windows::WindowEvent::UseGateway(name) => {
                    overlays.close_settings();
                    // Settings has closed, so a refusal is the shell's to show.
                    if let Err(error) = crate::client::switch_gateway(state, &name) {
                        let mut slot = state.error;
                        slot.set(Some(error));
                    }
                }
            }
        }
    });
    // Here, not in the sidebar, so each width outlives the sidebar while
    // setup hides it, and the menu bar can fold it too.
    use_context_provider(NavWidths::new);
    let route = use_route::<Route>();
    details.use_closed_when_hidden(&route);
    // Pages list the agents' requests that concern them (APP-031).
    let crate::app_requests::PlaceHere(mut here) =
        use_context_provider(|| crate::app_requests::PlaceHere(Signal::new(None)));
    use_effect(use_reactive!(|route| {
        let shown = route.place_and_id();
        if *here.peek() != shown {
            here.set(shown);
        }
    }));
    let appearance_page = matches!(route, Route::Appearance {});
    // The palette reaches workspace pages, which sign-in and setup replace.
    let navigable = !signing_in && !setup;
    overlays::use_open_pending(navigable);
    // Close overlays when sign-in or setup replaces the workspace, so they do
    // not reappear unasked afterwards.
    use_effect(move || {
        #[cfg(target_arch = "wasm32")]
        let gated = (state.sign_in)() || (state.setup)();
        #[cfg(not(target_arch = "wasm32"))]
        let gated = (state.setup)();
        if gated {
            overlays.close_all();
        }
    });
    // Ensure overlays opened via history interception or deep-link replay
    // never collide with sibling overlays.
    use_effect(move || {
        let settings_open = (open.settings)().is_some();
        let appearance_open = (open.appearance)();
        if settings_open || appearance_open {
            if *palette.peek() {
                palette.set(false);
            }
            if details.open.peek().is_some() {
                let mut details_open = details.open;
                details_open.set(None);
            }
            if *mode_prompts.peek() {
                let mut mp = mode_prompts;
                mp.set(false);
            }
            if tasks.current().is_some() {
                tasks.close();
            }
            overlays.close_ticket();
        }
    });
    // Navigation to another route closes mode prompts and the ticket opened
    // from the page left (settings & appearance are already closed by
    // OverlayNavigation on route changes).
    let mut last_route = use_signal(|| route.clone());
    use_effect(use_reactive!(|route| {
        if *last_route.peek() != route {
            last_route.set(route);
            overlays.close_mode_prompts();
            overlays.close_ticket();
        }
    }));
    let mut frame = use_signal(|| None::<std::rc::Rc<MountedData>>);
    // A menu item that changes the page can take the focused control away
    // with the page it leaves, which leaves later keys with the document
    // instead of this frame; it asks for focus back, given once drawn.
    let crate::menu::FrameFocus(mut refocus) =
        use_context_provider(|| crate::menu::FrameFocus(Signal::new(false)));
    use_effect(move || {
        if refocus() {
            refocus.set(false);
            if let Some(frame) = frame.peek().clone() {
                spawn(focus_frame(frame));
            }
        }
    });
    rsx! {
        Toaster { top: true,
        // Focusable so Ctrl+K reaches it wherever in the window focus is.
        AppFrame { class: "a206-shell", tabindex: "-1",
            onmounted: move |mounted: MountedEvent| {
                frame.set(Some(mounted.data()));
                focus_frame(mounted.data())
            },
            onkeydown: move |event: KeyboardEvent| {
                if let Some(command) = crate::menu::shortcut(&event) {
                    event.prevent_default();
                    // A held key runs its item once, as a menu does.
                    if !event.is_auto_repeating() {
                        crate::menu::run(command);
                    }
                    return;
                }
                if navigable && palette::opens(&event) {
                    event.prevent_default();
                    if can_open_palette(appearance_page, overlays.any_modal_open()) {
                        palette.set(true);
                    }
                }
            },
            crate::menu::MenuBar {}
            if navigable { Sidebar {} }
            AppMain {
                EnvironmentBand {}
                Notices {}
                AppView { id: "workspace-main",
                    if signing_in { SignInGate {} } else if setup { crate::setup::GatewaySetup {} } else { Outlet::<Route> {} }
                }
            }
            if navigable { palette::CommandPalette { open: palette, route } }
            if navigable { crate::tasks::TaskDialog {} }
            if navigable { crate::tickets::TicketDialog {} }
            if navigable { crate::settings_hub::SettingsDialog {} }
            if navigable { settings::ModePromptsDialog {} }
            if navigable { settings::AppearanceDialog { open: (state.appearance)(), onclose: move |_| { let mut open = state.appearance; open.set(false); } } }
            if navigable { crate::vault::VaultPairingDialog {} }
        }
        }
    }
}

/// Focuses the workspace frame, so keyboard shortcuts reach its handler.
async fn focus_frame(frame: std::rc::Rc<MountedData>) {
    match frame.set_focus(true).await {
        Ok(()) => {}
        // The terminal renderer has no element focus; there the
        // shortcut reaches the shell once the user focuses anything.
        Err(MountedError::NotSupported) => {}
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not focus the workspace for keyboard shortcuts"
            );
        }
    }
}

pub(crate) fn can_open_palette(appearance_page: bool, modal_open: bool) -> bool {
    !modal_open && !appearance_page
}

/// The last command's status (forwarded to `Toaster` so it never shifts the
/// layout), a gateway outage, build/drain notices, and a dismissible command
/// failure, above every page.
/// A sealed environment's band above every page of its window (ENV-031);
/// nothing in any other window.
#[component]
fn EnvironmentBand() -> Element {
    #[cfg(unix)]
    {
        rsx! { crate::environment::EnvironmentChrome {} }
    }
    #[cfg(not(unix))]
    {
        rsx! {}
    }
}

#[component]
fn Notices() -> Element {
    let mut state = use_context::<State>();
    let toasts = use_toasts();
    use_effect(move || {
        let status = (state.status)();
        if !status.is_empty() {
            toasts.show(ToastOptions {
                tone: ToastTone::Success,
                body: Some(status),
                ..ToastOptions::default()
            });
            state.status.set(String::new());
        }
    });
    rsx! {
        if let Some(report) = state.outage.read().clone() {
            div { class: "a206-status", ErrorNotice { report, title: "Gateway unreachable".to_string() } }
        }
        GatewayNotice {}
        if let Some(report) = state.error.read().clone() {
            div { class: "a206-status", ErrorNotice { report, dismiss: move |_| { let mut error = state.error; error.set(None); } } }
        }
    }
}

pub(crate) fn active_work_label(runs: usize, downloads: usize, background: usize) -> String {
    let mut parts = Vec::new();
    match runs {
        0 => {}
        1 => parts.push("1 agent run".to_owned()),
        r => parts.push(format!("{r} agent runs")),
    }
    match downloads {
        0 => {}
        1 => parts.push("1 download".to_owned()),
        d => parts.push(format!("{d} downloads")),
    }
    match background {
        0 => {}
        1 => parts.push("1 background delivery".to_owned()),
        b => parts.push(format!("{b} background deliveries")),
    }
    match parts.len() {
        0 => String::new(),
        1 => parts.remove(0),
        2 => format!("{} and {}", parts[0], parts[1]),
        _ => format!("{}, {} and {}", parts[0], parts[1], parts[2]),
    }
}

fn is_remote_target(target: &str) -> bool {
    !target.starts_with("Local")
}

/// Persistent banner prompting the user when the running gateway is on a
/// different build or is currently draining for a graceful restart.
/// Reads only `state.gateway` and `state.gateway_busy` (never `state.data`).
#[component]
fn GatewayNotice() -> Element {
    let state = use_context::<State>();
    let report = state.gateway.read().clone();
    let busy = (state.gateway_busy)();
    rsx! {
        GatewayNoticeView {
            report,
            busy,
            onaction: move |action| crate::control_gateway(state, action),
        }
    }
}

#[component]
fn GatewayNoticeView(
    report: Option<a206_core::GatewayReport>,
    busy: Option<a206_core::GatewayAction>,
    onaction: EventHandler<a206_core::GatewayAction>,
) -> Element {
    use a206_core::{BUILD_ID, GatewayAction, GatewayPhase};
    let mut dismissed = use_signal(|| None::<(String, u32, Option<String>, bool)>);
    // A restart-now confirmation names the gateway it was asked for, so it
    // never carries over to another the window switches to.
    let mut confirm_now = use_signal(|| None::<Option<String>>);

    let Some(report) = report else {
        return rsx! {};
    };
    if report.phase != GatewayPhase::Running {
        return rsx! {};
    }
    let Some(info) = report.info.as_ref() else {
        return rsx! {};
    };

    let active = info.active_work();
    let work = active_work_label(
        info.active_runs,
        info.active_downloads,
        info.active_background,
    );
    let draining = report.pending_restart || info.accepting_work == Some(false);
    let availability = Availability::enabled_when(busy.is_none());

    if draining {
        let title = if report.pending_restart {
            "Gateway restarting when idle"
        } else {
            "Gateway is draining"
        };
        let body = if report.pending_restart {
            if active > 0 {
                format!("Waiting for {work} to finish before restarting. New work is paused.")
            } else {
                "Background work finished; restarting gateway…".into()
            }
        } else if active > 0 {
            format!("New work is paused while {work} finishes.")
        } else {
            "New work is paused. Restart the gateway or resume accepting work.".into()
        };
        let confirming = confirm_now.read().as_ref() == Some(&crate::client::active_name());
        return rsx! {
            div { class: "a206-status",
                Alert { tone: AlertTone::Warning, title: rsx! { "{title}" },
                    p { "{body}" }
                    Cluster { gap: ClusterGap::S2,
                        if !report.pending_restart && active > 0 {
                            Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, availability: availability.clone(),
                                onclick: move |_| { confirm_now.set(None); onaction.call(GatewayAction::RestartWhenIdle); },
                                "Restart when idle"
                            }
                        }
                        if active == 0 {
                            if !report.pending_restart {
                                Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, availability: availability.clone(),
                                    onclick: move |_| { confirm_now.set(None); onaction.call(GatewayAction::Restart); },
                                    "Restart now"
                                }
                            }
                        } else if confirming {
                            Button { size: ButtonSize::Sm, variant: ButtonVariant::Danger, availability: availability.clone(),
                                onclick: move |_| { confirm_now.set(None); onaction.call(GatewayAction::Restart); },
                                "Confirm restart (interrupts work)"
                            }
                            Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                                onclick: move |_| confirm_now.set(None),
                                "Keep waiting"
                            }
                        } else {
                            Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, availability: availability.clone(),
                                onclick: move |_| confirm_now.set(Some(crate::client::active_name())),
                                "Restart now"
                            }
                        }
                        Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, availability,
                            onclick: move |_| { confirm_now.set(None); onaction.call(GatewayAction::CancelRestart); },
                            if report.pending_restart { "Cancel restart" } else { "Resume accepting work" }
                        }
                    }
                }
            }
        };
    }

    if !info.needs_restart(BUILD_ID) {
        return rsx! {};
    }
    let remote = is_remote_target(&report.target);
    #[cfg(not(target_arch = "wasm32"))]
    let client_replaced = !remote && a206_runtime::control::client_executable_replaced();
    #[cfg(target_arch = "wasm32")]
    let client_replaced = false;
    let outdated = info.is_outdated(BUILD_ID);
    let key = (
        report.target.clone(),
        info.pid,
        info.build.clone(),
        info.executable_replaced || client_replaced,
    );
    if dismissed.read().as_ref() == Some(&key) {
        return rsx! {};
    }

    let gw_build = info
        .build
        .as_deref()
        .unwrap_or("an older build (build ID not reported)");
    let title = if client_replaced || (info.executable_replaced && !outdated) {
        if remote {
            "Remote gateway executable was replaced"
        } else {
            "Gateway executable was replaced"
        }
    } else if remote {
        "Remote gateway is running a different build"
    } else {
        "Gateway is running an older build"
    };
    let mut body = if client_replaced {
        let active_gateway = crate::client::active_name();
        let raw_dir =
            (!info.data_dir.is_empty()).then(|| std::path::Path::new(info.data_dir.as_str()));
        #[cfg(not(target_arch = "wasm32"))]
        let default_dir = std::env::var_os("HOME")
            .map(|home| std::path::PathBuf::from(home).join(".agent206"))
            .map(|path| std::fs::canonicalize(&path).unwrap_or(path));
        #[cfg(target_arch = "wasm32")]
        let default_dir: Option<std::path::PathBuf> = None;
        #[cfg(not(target_arch = "wasm32"))]
        let data_dir = raw_dir.and_then(|dir| {
            let abs = if dir.is_absolute() {
                dir.to_path_buf()
            } else {
                std::env::current_dir().ok()?.join(dir)
            };
            Some(std::fs::canonicalize(&abs).unwrap_or(abs))
        });
        #[cfg(target_arch = "wasm32")]
        let data_dir = raw_dir.map(std::path::Path::to_path_buf);
        if let Some(restart_cmd) = a206_core::local_gateway_restart_command(
            active_gateway.as_deref(),
            data_dir.as_deref(),
            default_dir.as_deref(),
        ) {
            format!(
                "This client's and the running gateway's executable was replaced or removed on disk ({gw_build}). Relaunch Agent 206 or run `{restart_cmd}` from a terminal so sandboxes and agent sign-in can run."
            )
        } else {
            format!(
                "This client's and the running gateway's executable was replaced or removed on disk ({gw_build}). Relaunch Agent 206 or restart this local gateway from a terminal so sandboxes and agent sign-in can run."
            )
        }
    } else if info.executable_replaced && !outdated {
        if remote {
            format!(
                "The remote gateway's executable was replaced or removed on disk ({gw_build}). Restart the remote gateway so sandboxes and agent sign-in can run."
            )
        } else {
            format!(
                "The running gateway's executable was replaced or removed on disk ({gw_build}). Restart the gateway so sandboxes and agent sign-in can run; you will need to pair the vault again."
            )
        }
    } else if remote {
        format!(
            "Remote gateway is {gw_build}; this client is {BUILD_ID}. Update the remote agent206 binary, then restart the gateway."
        )
    } else {
        format!(
            "Running {gw_build}; this client is {BUILD_ID}. Restart the gateway to use the current build; you will need to pair the vault again."
        )
    };
    if active > 0 {
        body.push_str(&format!(" {work} in progress."));
    }
    let confirming = confirm_now.read().as_ref() == Some(&crate::client::active_name());

    rsx! {
        div { class: "a206-status",
            Alert { tone: AlertTone::Warning, title: rsx! { "{title}" },
                p { "{body}" }
                Cluster { gap: ClusterGap::S2,
                    if !client_replaced {
                        if active == 0 {
                            Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, availability: availability.clone(),
                                onclick: move |_| onaction.call(GatewayAction::RestartWhenIdle),
                                "Restart gateway"
                            }
                        } else {
                            Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, availability: availability.clone(),
                                onclick: move |_| { confirm_now.set(None); onaction.call(GatewayAction::RestartWhenIdle); },
                                "Restart when idle"
                            }
                            if confirming {
                                Button { size: ButtonSize::Sm, variant: ButtonVariant::Danger, availability: availability.clone(),
                                    onclick: move |_| { confirm_now.set(None); onaction.call(GatewayAction::Restart); },
                                    "Confirm restart (interrupts work)"
                                }
                                Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                                    onclick: move |_| confirm_now.set(None),
                                    "Keep waiting"
                                }
                            } else {
                                Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, availability: availability.clone(),
                                    onclick: move |_| confirm_now.set(Some(crate::client::active_name())),
                                    "Restart now"
                                }
                            }
                        }
                    }
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                        onclick: move |_| { confirm_now.set(None); dismissed.set(Some(key.clone())); },
                        "Dismiss"
                    }
                }
            }
        }
    }
}

#[component]
fn SignInGate() -> Element {
    #[cfg(target_arch = "wasm32")]
    {
        rsx! { crate::sign_in::SignIn {} }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        rsx! {}
    }
}

#[cfg(test)]
mod palette_shortcut_tests {
    use super::*;
    use a206_core::{GatewayInfo, GatewayPhase, GatewayReport};

    #[test]
    fn palette_shortcut_stays_closed_on_the_legacy_appearance_route() {
        assert!(!can_open_palette(true, false));
        assert!(!can_open_palette(false, true));
        assert!(can_open_palette(false, false));
    }

    fn render_notice(report: Option<GatewayReport>) -> String {
        #[component]
        fn Host(report: Option<GatewayReport>) -> Element {
            rsx! { GatewayNoticeView { report, busy: None, onaction: move |_| {} } }
        }
        let mut dom = VirtualDom::new_with_props(Host, HostProps { report });
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    fn info(build: Option<&str>, active_runs: usize, accepting_work: Option<bool>) -> GatewayInfo {
        GatewayInfo {
            pid: 123,
            version: "0.1.0".into(),
            protocol: 1,
            uptime_seconds: 10,
            data_dir: "/tmp/gw".into(),
            active_runs,
            active_downloads: 0,
            accepting_work,
            vault_paired: Some(true),
            tool_defaults: true,
            build: build.map(str::to_owned),
            active_background: 0,
            identity: None,
            model_sources: true,
            executable_replaced: false,
            pushes: false,
        }
    }

    #[test]
    fn gateway_notice_hides_when_build_matches_and_not_draining() {
        let report = GatewayReport::new(
            "Local · /tmp/gw".into(),
            GatewayPhase::Running,
            Some(info(Some(a206_core::BUILD_ID), 0, Some(true))),
            None,
        );
        let html = render_notice(Some(report));
        assert!(!html.contains("older build"), "{html}");
        assert!(!html.contains("draining"), "{html}");
    }

    #[test]
    fn gateway_notice_prompts_restart_for_older_local_and_remote_gateways() {
        let legacy_busy = GatewayReport::new(
            "Local · /tmp/gw".into(),
            GatewayPhase::Running,
            Some(info(None, 2, Some(true))),
            None,
        );
        let html = render_notice(Some(legacy_busy));
        assert!(html.contains("Gateway is running an older build"), "{html}");
        assert!(html.contains("2 agent runs in progress"), "{html}");
        assert!(html.contains("Restart when idle"), "{html}");
        assert!(html.contains("Restart now"), "{html}");

        let remote_outdated = GatewayReport::new(
            "ssh://example.com".into(),
            GatewayPhase::Running,
            Some(info(Some("0.1.0+deadbeef"), 0, Some(true))),
            None,
        );
        let html = render_notice(Some(remote_outdated));
        assert!(
            html.contains("Remote gateway is running a different build"),
            "{html}"
        );
        assert!(html.contains("Update the remote agent206 binary"), "{html}");
    }

    #[test]
    fn gateway_notice_shows_draining_and_reopened_drain_controls() {
        let pending = GatewayReport::new(
            "Local · /tmp/gw".into(),
            GatewayPhase::Running,
            Some(info(Some(a206_core::BUILD_ID), 1, Some(false))),
            None,
        )
        .with_pending_restart(true);
        let html = render_notice(Some(pending));
        assert!(html.contains("Gateway restarting when idle"), "{html}");
        assert!(html.contains("1 agent run"), "{html}");
        assert!(html.contains("Cancel restart"), "{html}");

        let reopened = GatewayReport::new(
            "Local · /tmp/gw".into(),
            GatewayPhase::Running,
            Some(info(Some(a206_core::BUILD_ID), 1, Some(false))),
            None,
        );
        let html = render_notice(Some(reopened));
        assert!(html.contains("Gateway is draining"), "{html}");
        assert!(html.contains("Restart when idle"), "{html}");
        assert!(html.contains("Resume accepting work"), "{html}");

        assert_eq!(
            active_work_label(0, 1, 1),
            "1 download and 1 background delivery"
        );
        assert_eq!(
            active_work_label(2, 1, 3),
            "2 agent runs, 1 download and 3 background deliveries"
        );
    }
}
