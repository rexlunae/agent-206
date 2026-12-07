//! Shared desktop/web/terminal application tree, composed with fc-dioxus.
//!
//! [`App`] provides the theme and router; [`shell::Shell`] is the persistent
//! layout around every page; [`client`] talks to the gateway and [`state`]
//! holds what it reported. Each page area lives in its own module.
#![forbid(unsafe_code)]
mod activity;
mod agent_files;
mod appearance_navigation;
mod audit;
mod budgets;
mod catalogs;
mod client;
mod connections;
mod conversation;
mod error;
mod extensions;
mod files;
mod health;
mod imports;
mod inbox;
mod mcp;
mod memory;
mod messengers;
mod operations;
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
mod shell;
#[cfg(target_arch = "wasm32")]
mod sign_in;
mod skills;
mod slash;
mod state;
#[cfg(test)]
mod streaming_tests;
mod subagents;
mod teams;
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
pub(crate) use client::{call, control_gateway, dispatch, refresh};
use fc_dioxus::prelude::*;
use route::Route;
pub(crate) use shell::{PageFrame, PageIcon, Shell};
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
    appearance_navigation::use_navigation();
    let theme = use_signal(|| ThemeChoice::from_design(Design::Helix));
    use_context_provider(|| theme);
    let picked = theme();
    rsx! {
        document::Title { "Agent 206" }
        if terminal_mode() {
            // The terminal host has no resource or HTML parser provider.
            style { {include_str!("../assets/app.css")} }
        } else {
            document::Stylesheet { href: asset!("/assets/app.css") }
        }
        FutureCss { theme: picked.theme(false), design: picked.design, palette: picked.palette,
            stylesheets: if terminal_mode() { Stylesheets::Inline } else { Stylesheets::Automatic },
            // The terminal paints a field from its value attribute alone.
            field_text: if terminal_mode() { FieldText::Echoed } else { FieldText::Host },
            Router::<Route> {}
        }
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

    /// The declared values only, so a test does not reject a selector or a
    /// property name that happens to contain a color word.
    fn values(block: &str) -> Vec<String> {
        block
            .split(';')
            .filter_map(|declaration| declaration.split_once(':'))
            .map(|(_, value)| value.trim().to_owned())
            .collect()
    }

    /// Workspace chrome must be painted from theme tokens, so a theme switch
    /// changes it. A hardcoded color would not follow the palette.
    #[test]
    fn workspace_chrome_is_painted_from_theme_tokens() {
        for selector in [
            ".a206-topbar",
            ".a206-sidebar",
            ".a206-chat-header",
            ".a206-statusbar",
            ".a206-sidebar .a206-nav-active, .a206-sidebar .fc-btn[aria-pressed=\"true\"]",
        ] {
            let block = rule(APP_CSS, selector);
            let values = values(&block);
            assert!(
                values.iter().any(|value| value.contains("var(--fc-")),
                "{selector} does not use a theme token: {block}"
            );
            for value in &values {
                for hardcoded in ["#", "rgb(", "hsl(", "white", "black"] {
                    assert!(
                        !value.starts_with(hardcoded),
                        "{selector} hardcodes `{hardcoded}`: {value}"
                    );
                }
            }
        }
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
