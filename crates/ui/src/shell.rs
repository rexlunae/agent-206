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
    // Here, not in the sidebar, so each width outlives the sidebar while
    // setup hides it, and the menu bar can fold it too.
    use_context_provider(NavWidths::new);
    let route = use_route::<Route>();
    details.use_closed_when_hidden(&route);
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
