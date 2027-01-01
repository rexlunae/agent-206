//! The Agent 206 desktop app, drawn with gpui.
//!
//! It talks to the gateway through the same controller the other clients
//! use ([`a206_runtime::control::GatewayController`]), and draws with
//! future-css's designs through future-css-gpui, so it looks like the web
//! client in every design, palette and scheme.
#![forbid(unsafe_code)]

mod act;
mod agents;
mod app;
mod chat;
mod commands;
mod details;
mod dialogs;
mod environments;
mod extensions;
mod files;
mod finder;
mod folders;
mod forms;
mod gateway;
mod gateways;
mod graphs;
mod helpers;
mod imports;
mod joshua;
mod layout;
mod limits;
mod memory;
mod menu;
mod messengers;
mod models;
mod pages;
mod places;
mod platform_icon;
mod providers;
#[cfg(any(test, feature = "preview"))]
mod sample;
mod schedules;
mod search;
mod settings;
mod start;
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
use gpui_kit::{
    App, Bounds, Entity, KeyBinding, Pixels, Window, WindowBounds, WindowOptions, px, size,
};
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

/// Why the app could not show its window.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("there is no screen to open a window on")]
    NoScreen,
    #[error("the window could not be opened")]
    Window(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Open the desktop window on the gateway `target` names, and run until it
/// closes. `failed` hears why it could not open. It is to end the process
/// with an error, since on macOS nothing after the app's end is reached.
pub fn run(target: Target, failed: impl FnOnce(StartError) + 'static) {
    #[cfg(target_os = "linux")]
    platform_icon::ensure_linux_desktop_integration();
    launch(true, failed, move |window, cx| {
        layout::load(&target.root, cx);
        let gateway = gateway::register(target, cx);
        workspace(gateway, Place::Home, window, cx)
    });
}

/// Open the window of the sealed environment `id` of the profile at
/// `main_root`, and run until it closes. An environment has one window: if it
/// is open already, that one comes to the front instead. `after_lock`: it
/// opens because the environment was locked, and leaves the user where they
/// are. `failed` is as for [`run`].
#[cfg(unix)]
pub fn run_environment(
    main_root: std::path::PathBuf,
    id: a206_core::Id,
    after_lock: bool,
    failed: impl FnOnce(StartError) + 'static,
) {
    use environments::window::EnvironmentWindow;
    if a206_runtime::environments::Claim::is_taken(&main_root, id) {
        return;
    }
    launch(!after_lock, failed, move |window, cx| {
        layout::borrow(&main_root, cx);
        cx.new(|cx| EnvironmentWindow::open(main_root, id, after_lock, window, cx))
    });
}

/// What a preview shows first, and in which theme.
#[cfg(feature = "preview")]
#[derive(Debug, Clone, Default)]
pub struct Preview {
    /// A page by its rail label, "settings:<section>", or a conversation:
    /// "conversation" (waits on an approval), "requests" (waits on everything
    /// else) or "finished". "environment" is the window of a sealed one, and
    /// "locked" that of one that is not unlocked.
    pub page: Option<String>,
    pub design: Option<String>,
    pub scheme: Option<String>,
}

/// Open the window on made-up conversations in place of a gateway's, for
/// previews and screenshots. Nothing it sends reaches a gateway.
#[cfg(feature = "preview")]
pub fn preview(preview: Preview, failed: impl FnOnce(StartError) + 'static) {
    let mut sample = sample::Sample::new();
    let (approving, asking, finished) = (sample.approving, sample.asking, sample.finished);
    let settings = &mut sample.snapshot.settings;
    if let Some(design) = preview.design {
        settings.theme_design = design;
    }
    if let Some(scheme) = preview.scheme {
        settings.theme_scheme = scheme;
    }
    let place = match preview.page.as_deref() {
        #[cfg(unix)]
        Some(page @ ("environment" | "locked")) => {
            return preview_environment(sample, page, failed);
        }
        Some("conversation") => Place::Chat(Some(approving)),
        Some("requests") => Place::Chat(Some(asking)),
        Some("finished") => Place::Chat(Some(finished)),
        Some(page) => Place::named(page).unwrap_or(Place::Home),
        None => Place::Home,
    };
    launch(true, failed, move |window, cx| {
        let gateway = cx.new(|_| sample.gateway());
        workspace(gateway, place, window, cx)
    });
}

/// Open the window of a made-up environment that holds `sample`.
#[cfg(all(feature = "preview", unix))]
fn preview_environment(
    sample: sample::Sample,
    page: &str,
    failed: impl FnOnce(StartError) + 'static,
) {
    use environments::{Seal, window};
    use std::cell::RefCell;
    struct Within(RefCell<Option<sample::Sample>>);
    impl window::Outside for Within {
        fn gateway(&self, seal: Seal, cx: &mut App) -> Entity<gateway::Gateway> {
            let sample = self.0.take().unwrap_or_else(sample::Sample::new);
            cx.new(|_| sample.within(seal))
        }

        fn claim(&self, _: &Window, _: &mut gpui_kit::Context<window::EnvironmentWindow>) {}

        fn reopen(&self) {
            std::process::exit(0)
        }
    }
    let main = sample::Sample::new().vault;
    let unlocked = page != "locked";
    let known = main.borrow().environments.clone();
    let Some(shown) = known.iter().find(|known| known.unlocked == unlocked) else {
        return;
    };
    let (id, within) = (shown.record.id, Within(RefCell::new(Some(sample))));
    let main = vault::Broker::Sample(main);
    launch(true, failed, move |window, cx| {
        cx.new(|cx| window::EnvironmentWindow::new(main, id, within, false, window, cx))
    });
}

/// The workspace on `gateway`, at `place`.
fn workspace(
    gateway: Entity<gateway::Gateway>,
    place: Place,
    window: &mut Window,
    cx: &mut App,
) -> Entity<app::Workspace> {
    cx.new(|cx| {
        let mut workspace = app::Workspace::new(gateway, window, cx);
        workspace.open(place, window, cx);
        workspace
    })
}

/// Run the app with the one window that shows `view`. It takes the keyboard
/// as it opens if `focus` is set. `failed` hears why it did not open.
fn launch<V: Render>(
    focus: bool,
    failed: impl FnOnce(StartError) + 'static,
    view: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) {
    // Without a screen it would run on with nothing to see.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if !matches!(gpui_kit::guess_compositor(), "Wayland" | "X11") {
        return failed(StartError::NoScreen);
    }
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            bind_quit(cx);
            let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
            let mut options = window_options(bounds);
            options.focus = focus;
            let opening = gpui_kit::open_window(options, cx, view);
            cx.spawn(async move |cx| {
                if let Err(error) = opening.await {
                    failed(StartError::Window(error.into()));
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}
