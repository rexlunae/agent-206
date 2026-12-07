//! The persistent route layout: header, sidebar, notices, the page outlet
//! and the status bar. Navigation does not restart the gateway connection or
//! its polling.
use crate::{
    State, appearance_navigation,
    client::{refresh, setup_required},
    conversation, empty_snapshot,
    error::ErrorNotice,
    palette,
    route::Route,
    settings,
    state::{preloaded, theme_from},
};
use fc_dioxus::prelude::*;
mod header;
mod page;
mod sidebar;
use header::Header;
pub(crate) use page::{PageFrame, PageIcon};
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
        appearance: use_context::<appearance_navigation::Open>().0,
        setup: use_signal(setup_required),
        #[cfg(target_arch = "wasm32")]
        sign_in: use_signal(|| false),
        navigator: navigator(),
    };
    use_context_provider(|| state);
    use_context_provider(conversation::Drafts::new);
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
                let loaded = *state.loaded.peek();
                if loaded && !themed {
                    theme.set(theme_from(&state.data.peek().settings));
                }
                themed = loaded;
            } else {
                // Whatever is chosen next gets its own theme on its first snapshot.
                themed = false;
            }
            futures_timer::Delay::new(std::time::Duration::from_secs(2)).await;
        }
    });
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
    let mut palette = use_signal(|| false);
    let route = use_route::<Route>();
    let appearance_page = matches!(route, Route::Appearance {});
    // The palette reaches workspace pages, which sign-in and setup replace.
    let navigable = !signing_in && !setup;
    appearance_navigation::use_open_pending(navigable);
    // Close it when they do, so it does not reappear unasked afterwards.
    use_effect(move || {
        #[cfg(target_arch = "wasm32")]
        let gated = (state.sign_in)() || (state.setup)();
        #[cfg(not(target_arch = "wasm32"))]
        let gated = (state.setup)();
        if gated && *palette.peek() {
            palette.set(false);
        }
        if gated && *state.appearance.peek() {
            let mut appearance = state.appearance;
            appearance.set(false);
        }
    });
    rsx! {
        // Focusable so Ctrl+K reaches it wherever in the window focus is.
        div { class: "a206-shell a206-app", tabindex: "-1",
            onmounted: move |mounted: MountedEvent| async move {
                match mounted.data().set_focus(true).await {
                    Ok(()) => {}
                    // The terminal renderer has no element focus; there the
                    // shortcut reaches the shell once the user focuses anything.
                    Err(MountedError::NotSupported) => {}
                    Err(error) => {
                        tracing::warn!(error = &error as &dyn std::error::Error, "could not focus the workspace for keyboard shortcuts");
                    }
                }
            },
            onkeydown: move |event: KeyboardEvent| {
                if navigable && palette::opens(&event) {
                    event.prevent_default();
                    if can_open_palette(appearance_page, *state.appearance.peek()) {
                        palette.set(true);
                    }
                }
            },
            Header { palette, navigable }
            if navigable { palette::CommandPalette { open: palette, route } }
            if navigable { settings::AppearanceDialog { open: (state.appearance)(), onclose: move |_| { let mut open = state.appearance; open.set(false); } } }
            Notices {}
            div { class: "a206-workspace",
                Split { label: name!("Workspace navigation width"), default_value: 18.0, min: 12.0, max: 32.0,
                    primary: rsx! { Sidebar {} },
                    secondary: rsx! { main { class: "a206-main", id: "workspace-main",
                        if signing_in { SignInGate {} } else if setup { crate::setup::GatewaySetup {} } else { Outlet::<Route> {} }
                    } }
                }
            }
            StatusBar {}
        }
    }
}

fn can_open_palette(appearance_page: bool, appearance_open: bool) -> bool {
    !appearance_open && !appearance_page
}

/// The last command's status, a gateway outage and a dismissible command
/// failure, above every page.
#[component]
fn Notices() -> Element {
    let state = use_context::<State>();
    let status = (state.status)();
    rsx! {
        if !status.is_empty() { div { class: "a206-status", role: "status", "{status}" } }
        if let Some(report) = state.outage.read().clone() {
            div { class: "a206-status", ErrorNotice { report, title: "Gateway unreachable".to_string() } }
        }
        if let Some(report) = state.error.read().clone() {
            div { class: "a206-status", ErrorNotice { report, dismiss: move |_| { let mut error = state.error; error.set(None); } } }
        }
    }
}

/// The gateway's connection and what the workspace holds.
#[component]
fn StatusBar() -> Element {
    let state = use_context::<State>();
    let connected = (state.connected)();
    let counts = crate::use_snapshot(|snapshot| (snapshot.threads.len(), snapshot.projects.len()));
    let (conversations, projects) = counts();
    rsx! { footer { class: "a206-statusbar",
        LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::Gateway {}.to_string(),
            Badge { tone: if connected { BadgeTone::Success } else { BadgeTone::Warning }, dot: true, if connected { "Gateway connected" } else { "Gateway offline" } }
        }
        span { "{conversations} conversations · {projects} projects" }
        span { "Agent 206 / development preview" }
    } }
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

    #[test]
    fn palette_shortcut_stays_closed_on_the_legacy_appearance_route() {
        assert!(!can_open_palette(true, false));
        assert!(!can_open_palette(false, true));
        assert!(can_open_palette(false, false));
    }
}
