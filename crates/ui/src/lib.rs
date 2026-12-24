//! Shared desktop/web/terminal application tree, composed with fc-dioxus.
//!
//! [`App`] provides the theme and router; [`shell::Shell`] is the persistent
//! layout around every page; [`client`] talks to the gateway and [`state`]
//! holds what it reported. Each page area lives in its own module.
#![forbid(unsafe_code)]
mod activity;
mod agent_files;
mod agents;
mod app_requests;
mod audit;
mod budgets;
mod catalogs;
mod client;
mod connections;
mod conversation;
mod desktop_windows;
mod elsewhere;
#[cfg(unix)]
mod environment;
#[cfg(unix)]
mod environments;
mod error;
mod extensions;
mod files;
mod folder_picker;
mod folders;
mod forms;
mod fresh;
mod gateway_link;
mod graphs;
mod health;
mod imports;
mod inbox;
mod joshua;
mod joshua_exposure;
mod joshua_options;
mod keyboard;
#[cfg(test)]
mod keyboard_tests;
mod mcp;
mod memory;
mod menu;
mod messengers;
mod operations;
mod overlays;
mod pages;
mod palette;
mod profiles;
mod prompts;
#[cfg(test)]
mod readable_tests;
#[cfg(test)]
mod render_counter;
mod route;
mod running;
mod schedules;
mod search;
mod search_services;
mod settings;
mod settings_hub;
mod setup;
mod shared_providers;
mod shell;
#[cfg(target_arch = "wasm32")]
mod sign_in;
mod skills;
mod slash;
mod state;
#[cfg(test)]
mod streaming_tests;
mod subagents;
mod tasks;
mod teams;
mod tickets;
mod tone;
mod tools;
mod totp_enrollment;
mod vault;
mod vault_backend;
#[cfg(target_arch = "wasm32")]
mod web_client;
#[cfg(target_arch = "wasm32")]
mod web_vault;
mod welcome;
#[cfg(target_arch = "wasm32")]
use a206_core::Ignore;
#[cfg(not(target_arch = "wasm32"))]
pub use client::configure;
#[cfg(target_arch = "wasm32")]
pub(crate) use client::request;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use client::{PROFILE, SETUP_ERROR, TARGET, connect};
pub(crate) use client::{
    Saving, call, control_gateway, control_gateway_with, dispatch, refresh, send_from, submit,
};
#[cfg(unix)]
pub use environment::{configure_environment, open_environment_window};
use fc_dioxus::prelude::*;
use route::Route;
pub(crate) use shell::{PageColumn, PageFrame, Shell, View};
#[cfg(test)]
pub(crate) use state::Preloaded;
pub(crate) use state::{
    State, empty_snapshot, use_snapshot, use_thread, use_thread_with, without_messages,
};
#[cfg(target_arch = "wasm32")]
pub(crate) use web_client::{
    captured, forget_web_session, store_web_session, web_post, web_request, web_session,
};

#[cfg(not(target_arch = "wasm32"))]
static TERMINAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Select terminal rendering, including text alternatives and the refusal of
/// vault controls until the renderer supports secure secret input.
#[cfg(not(target_arch = "wasm32"))]
pub fn configure_terminal() {
    TERMINAL.store(true, std::sync::atomic::Ordering::Relaxed);
}
/// Whether this process is a sealed environment's window (ENV-030).
pub(crate) fn environment_window() -> bool {
    #[cfg(unix)]
    {
        environment::window().is_some()
    }
    #[cfg(not(unix))]
    {
        false
    }
}
fn terminal_mode() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        TERMINAL.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// The desktop window's configuration, with the app's system menu bar.
#[cfg(feature = "desktop")]
pub use menu::desktop::config as desktop_config;

#[component]
pub fn App() -> Element {
    // Consume the bootstrap fragment before the router sees the initial location.
    #[cfg(target_arch = "wasm32")]
    use_hook(|| {
        // Captures a fresh authorization fragment; failures surface on the first request.
        web_session().ignore();
    });
    // Desktop supplies history itself; the terminal and SSR also need a history.
    #[cfg(not(target_arch = "wasm32"))]
    use_hook(|| {
        use dioxus::history::{History, MemoryHistory, provide_history_context};
        use std::rc::Rc;
        if try_consume_context::<Rc<dyn History>>().is_none() {
            provide_history_context(Rc::new(MemoryHistory::default()));
        }
    });
    overlays::use_navigation();
    keyboard::use_defaults();
    let theme = use_signal(|| ThemeChoice::from_design(Design::Helix));
    use_context_provider(|| theme);
    let picked = theme();
    // Inline stylesheets on live native hosts (Desktop WebKit and TUI) so styles
    // apply synchronously in the first DOM commit with zero flash of unstyled
    // content, while keeping linked stylesheets on wasm32 and SSR tests.
    let inline_css = terminal_mode() || desktop_windows::active();
    rsx! {
        document::Title { "Agent 206" }
        if inline_css {
            style { {include_str!("../assets/app.css")} }
        } else {
            document::Stylesheet { href: asset!("/assets/app.css") }
        }
        FutureCss { theme: picked.theme(false), design: picked.design, palette: picked.palette,
            stylesheets: if inline_css { Stylesheets::Inline } else { Stylesheets::Automatic },
            // The terminal paints a field from its value attribute alone.
            field_text: if terminal_mode() { FieldText::Echoed } else { FieldText::Host },
            Sealed { Router::<Route> {} }
        }
    }
}

/// In a sealed environment's window, nothing past the unlock form renders
/// until the environment is unlocked (ENV-033); elsewhere, the app itself.
#[component]
fn Sealed(children: Element) -> Element {
    #[cfg(unix)]
    {
        rsx! { environment::EnvironmentGate { {children} } }
    }
    #[cfg(not(unix))]
    {
        children
    }
}

#[cfg(test)]
mod surface_theme_tests {
    const APP_CSS: &str = include_str!("../assets/app.css");

    /// The declarations inside the rule that starts with `selector {`.
    fn rule(css: &str, selector: &str) -> String {
        let opener = format!("{selector} {{");
        let start = css
            .find(&opener)
            .unwrap_or_else(|| panic!("no rule for `{selector}`"));
        let body = &css[start + opener.len()..];
        let end = body
            .find('}')
            .unwrap_or_else(|| panic!("`{selector}` never closes"));
        body[..end].to_owned()
    }

    /// A card heading keeps the card's own foreground, so accent text chosen
    /// for the page background is not reused on a tinted card.
    #[test]
    fn card_headings_inherit_their_surface_foreground() {
        let block = rule(APP_CSS, ".a206-page .fc-card h2");
        assert!(block.contains("color: inherit"), "{block}");
        let feature = rule(APP_CSS, ".a206-page .fc-card--feature h2");
        assert!(
            feature.contains("var(--fc-theme-feature-fg"),
            "feature card h2 must use the feature foreground: {feature}"
        );
    }
}
