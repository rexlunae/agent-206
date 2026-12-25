//! The Agent 206 desktop app, drawn with gpui.
//!
//! It talks to the gateway through the same controller the other clients
//! use ([`a206_runtime::control::GatewayController`]), and draws with
//! future-css's designs through future-css-gpui, so it looks like the web
//! client in every design, palette and scheme.
#![forbid(unsafe_code)]

mod agents;
mod app;
mod chat;
mod commands;
mod details;
mod extensions;
mod files;
mod finder;
mod folders;
mod forms;
mod gateway;
mod graphs;
mod imports;
mod joshua;
mod limits;
mod memory;
mod messengers;
mod models;
mod pages;
mod places;
mod platform_icon;
mod providers;
#[cfg(any(test, feature = "preview"))]
mod sample;
mod schedules;
mod settings;
mod terminal;
#[cfg(test)]
mod tests;
mod theme;
mod tickets;
mod trust;
mod ui;
mod vault;
mod waiting;
mod watchers;

pub use gateway::Target;
use gpui_kit::component::TitleBar;
use gpui_kit::prelude::*;
use gpui_kit::{App, Bounds, KeyBinding, Pixels, WindowBounds, WindowOptions, px, size};
use places::Place;

gpui_kit::actions!(agent206_desktop, [Quit]);

/// Register the platform Quit shortcut (`Cmd+Q` on macOS, `Ctrl+Q` elsewhere).
pub(crate) fn bind_quit(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    #[cfg(target_os = "macos")]
    let key = "cmd-q";
    #[cfg(not(target_os = "macos"))]
    let key = "ctrl-q";
    cx.bind_keys([KeyBinding::new(key, Quit, None)]);
}

/// Window options for the main desktop window: client-owned title bar dragging
/// (so [`TitleBar`] handles moving, maximizing, and Linux CSD window controls)
/// while keeping the application title and desktop ID for taskbars and WMs.
pub(crate) fn window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    let mut options = TitleBar::window_options();
    if let Some(titlebar) = options.titlebar.as_mut() {
        titlebar.title = Some("Agent 206".into());
    }
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    options.window_min_size = Some(size(px(720.), px(480.)));
    options.app_id = Some("agent206".to_owned());
    options.icon = platform_icon::window_icon();
    options
}

/// Open the desktop window on the gateway `target` names, and run until it
/// closes.
pub fn run(target: Target) {
    launch(move |cx| gateway::register(target, cx), Place::Home);
}

/// What a preview shows first, and in which theme.
#[cfg(feature = "preview")]
#[derive(Debug, Clone, Default)]
pub struct Preview {
    /// A page by its rail label, "settings:<section>", or a conversation:
    /// "conversation" (waits on an approval), "requests" (waits on everything
    /// else) or "finished".
    pub page: Option<String>,
    pub design: Option<String>,
    pub scheme: Option<String>,
}

/// Open the window on made-up conversations in place of a gateway's, for
/// previews and screenshots. Nothing it sends reaches a gateway.
#[cfg(feature = "preview")]
pub fn preview(preview: Preview) {
    let sample::Sample {
        mut snapshot,
        approving,
        asking,
        finished,
        answers,
        vault,
    } = sample::Sample::new();
    let settings = &mut snapshot.settings;
    if let Some(design) = preview.design {
        settings.theme_design = design;
    }
    if let Some(scheme) = preview.scheme {
        settings.theme_scheme = scheme;
    }
    let place = match preview.page.as_deref() {
        Some("conversation") => Place::Chat(Some(approving)),
        Some("requests") => Place::Chat(Some(asking)),
        Some("finished") => Place::Chat(Some(finished)),
        Some(page) => Place::named(page).unwrap_or(Place::Home),
        None => Place::Home,
    };
    launch(
        move |cx| {
            cx.new(|_| {
                let mut gateway = gateway::Gateway::preloaded(snapshot, answers);
                gateway.vault = vault::Place::Here(vault::Broker::Sample(vault));
                gateway
            })
        },
        place,
    );
}

fn launch(
    gateway: impl FnOnce(&mut App) -> gpui_kit::Entity<gateway::Gateway> + 'static,
    place: Place,
) {
    #[cfg(target_os = "linux")]
    platform_icon::ensure_linux_desktop_integration();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            bind_quit(cx);
            let gateway = gateway(cx);
            let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
            let options = window_options(bounds);
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let mut workspace = app::Workspace::new(gateway, window, cx);
                    workspace.open(place, window, cx);
                    workspace
                })
            })
            .detach_and_log_err(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}
