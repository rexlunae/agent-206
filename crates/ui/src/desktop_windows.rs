//! Native OS secondary windows for major dialogs on Dioxus Desktop.
//!
//! On Web, TUI, and headless UI tests (`DesktopContext` absent), [`active`]
//! returns `false` and the application renders `fc-dioxus` HTML `<dialog>`
//! overlays instead. On Desktop, Settings, Appearance, and Mode Prompts open as
//! real OS-managed secondary windows sharing live gateway state.

use a206_core::{ErrorReport, GatewayAction, GatewayReport, Snapshot};

/// Which top-level dialog a native desktop secondary window hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WindowKind {
    Settings,
    Appearance,
    ModePrompts,
}

/// Authoritative gateway state synchronized from the main window to open
/// native secondary windows.
#[derive(Clone, PartialEq)]
pub(crate) struct MainSync {
    pub(crate) snapshot: Snapshot,
    pub(crate) gateway: Option<GatewayReport>,
    pub(crate) connected: bool,
    pub(crate) outage: Option<ErrorReport>,
    pub(crate) gateway_busy: Option<GatewayAction>,
    pub(crate) gateway_generation: u64,
}

/// Cross-window lifecycle and navigation events sent from a secondary window
/// back to the main [`crate::Shell`].
#[cfg(feature = "desktop")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WindowEvent {
    Closed(WindowKind),
    OpenAppearance,
    OpenModePrompts,
    OpenTask(crate::tasks::Task),
    OpenSetup,
    StartChat {
        provider: uuid::Uuid,
        model: Option<String>,
    },
    /// Switch the main window to the profile's gateway with this name.
    UseGateway(String),
}

#[cfg(feature = "desktop")]
mod imp {
    use super::{MainSync, WindowEvent, WindowKind};
    use crate::{
        State,
        overlays::{DialogBusy, Open, Overlays, SettingsSection},
        state::{empty_snapshot, theme_from},
    };
    use dioxus::desktop::{Config, LogicalSize, WeakDesktopContext, WindowBuilder};
    use dioxus::history::{History, MemoryHistory, provide_history_context};
    use dioxus::prelude::*;
    use fc_dioxus::prelude::*;
    use std::{
        cell::RefCell,
        collections::HashMap,
        rc::Rc,
        sync::{Mutex, OnceLock},
    };
    use tokio::sync::{mpsc, watch};

    thread_local! {
        static OPEN_WINDOWS: RefCell<HashMap<WindowKind, WeakDesktopContext>> =
            RefCell::new(HashMap::new());
    }

    struct Bridge {
        sync_tx: watch::Sender<MainSync>,
        section_tx: watch::Sender<SettingsSection>,
        event_tx: mpsc::UnboundedSender<WindowEvent>,
        event_rx: Mutex<Option<mpsc::UnboundedReceiver<WindowEvent>>>,
    }

    fn bridge() -> &'static Bridge {
        static BRIDGE: OnceLock<Bridge> = OnceLock::new();
        BRIDGE.get_or_init(|| {
            let (sync_tx, _) = watch::channel(MainSync {
                snapshot: empty_snapshot(),
                gateway: None,
                connected: true,
                outage: None,
                gateway_busy: None,
                gateway_generation: 0,
            });
            let (section_tx, _) = watch::channel(SettingsSection::General);
            let (event_tx, event_rx) = mpsc::unbounded_channel();
            Bridge {
                sync_tx,
                section_tx,
                event_tx,
                event_rx: Mutex::new(Some(event_rx)),
            }
        })
    }

    /// True when running inside a real Dioxus Desktop window (never in Web, TUI, or tests).
    pub(crate) fn active() -> bool {
        try_consume_context::<dioxus::desktop::DesktopContext>().is_some()
    }

    /// Whether major dialogs open as native secondary windows. A sealed
    /// environment's window keeps them inside itself instead, where its
    /// input reaches the inactivity listener and its lock closes them
    /// (ENV-021, ENV-033).
    pub(crate) fn secondary() -> bool {
        active() && !crate::environment_window()
    }

    /// Broadcast the main window's latest gateway state to open secondary windows.
    pub(crate) fn sync_main(sync: MainSync) {
        bridge().sync_tx.send_replace(sync);
    }

    /// Take the receiver notified whenever a secondary OS window closes or
    /// requests a destination hosted by the main shell.
    pub(crate) fn take_events_rx() -> Option<mpsc::UnboundedReceiver<WindowEvent>> {
        bridge()
            .event_rx
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    /// Open (or focus) the native OS window for `Settings` at `section`.
    pub(crate) fn open_settings(section: SettingsSection) {
        bridge().section_tx.send_replace(section);
        open_or_focus(WindowKind::Settings, "Settings — Agent 206", (980.0, 740.0));
    }

    /// Open (or focus) the native OS window for `Appearance`.
    pub(crate) fn open_appearance() {
        open_or_focus(
            WindowKind::Appearance,
            "Appearance — Agent 206",
            (760.0, 620.0),
        );
    }

    /// Open (or focus) the native OS window for `Mode Prompts & Defaults`.
    pub(crate) fn open_mode_prompts() {
        open_or_focus(
            WindowKind::ModePrompts,
            "Mode Prompts — Agent 206",
            (760.0, 640.0),
        );
    }

    /// Close a secondary OS window if it is currently open.
    pub(crate) fn close(kind: WindowKind) {
        let existing = OPEN_WINDOWS.with(|map| map.borrow_mut().remove(&kind));
        if let Some(weak) = existing
            && let Some(ctx) = weak.upgrade()
        {
            ctx.close();
        }
    }

    /// When invoked from a native secondary window (such as Settings), forwards
    /// a chat-creation request for `provider` to the main shell, closes Settings,
    /// and returns `true`. Returns `false` in the main window.
    pub(crate) fn request_start_chat(provider: uuid::Uuid, model: Option<String>) -> bool {
        if try_consume_context::<WindowKind>().is_none() {
            return false;
        }
        if let Err(error) = bridge()
            .event_tx
            .send(WindowEvent::StartChat { provider, model })
        {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "main window event channel closed before StartChat could be delivered"
            );
        }
        close(WindowKind::Settings);
        true
    }

    /// From a native secondary window, asks the main shell, which owns the
    /// workspace, to switch gateways, closes Settings and returns `true`.
    /// Returns `false` in the main window.
    pub(crate) fn request_use_gateway(name: String) -> bool {
        if try_consume_context::<WindowKind>().is_none() {
            return false;
        }
        if let Err(error) = bridge().event_tx.send(WindowEvent::UseGateway(name)) {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "main window event channel closed before UseGateway could be delivered"
            );
        }
        close(WindowKind::Settings);
        true
    }

    fn open_or_focus(kind: WindowKind, title: &str, (width, height): (f64, f64)) {
        let Some(host) = try_consume_context::<dioxus::desktop::DesktopContext>() else {
            return;
        };
        let focused = OPEN_WINDOWS.with(|map| {
            let mut map = map.borrow_mut();
            if let Some(weak) = map.get(&kind) {
                if let Some(ctx) = weak.upgrade() {
                    ctx.window.set_focus();
                    return true;
                }
                map.remove(&kind);
            }
            false
        });
        if focused {
            return;
        }

        let dom =
            VirtualDom::new_with_props(SecondaryWindowRoot, SecondaryWindowRootProps { kind });
        let cfg = Config::new().with_window(
            WindowBuilder::new()
                .with_title(title)
                .with_inner_size(LogicalSize::new(width, height))
                .with_min_inner_size(LogicalSize::new(560.0, 420.0))
                .with_resizable(true)
                .with_decorations(true),
        );
        let pending = host.new_window(dom, cfg);
        spawn(async move {
            let ctx = pending.await;
            OPEN_WINDOWS.with(|map| {
                map.borrow_mut().insert(kind, Rc::downgrade(&ctx));
            });
        });
    }

    // Rust 1.100 reports code the `Routable` derive generates for this
    // enum as unreachable. The derive is upstream, so the lint is allowed
    // in this one module, which holds only the derived enum.
    mod secondary_route {
        #![allow(unreachable_code)]
        use super::*;

        #[derive(Clone, Debug, PartialEq, Routable)]
        pub(super) enum SecondaryRoute {
            #[route("/")]
            Root {},
            #[route("/:..segments")]
            Fallback { segments: Vec<String> },
        }
    }
    use secondary_route::SecondaryRoute;

    #[component]
    fn Root() -> Element {
        rsx! { SecondaryWindowContent {} }
    }

    #[component]
    fn Fallback(segments: Vec<String>) -> Element {
        let _ = segments;
        rsx! { SecondaryWindowContent {} }
    }

    #[component]
    fn SecondaryWindowRoot(kind: WindowKind) -> Element {
        use_hook(|| {
            if try_consume_context::<Rc<dyn History>>().is_none() {
                provide_history_context(Rc::new(MemoryHistory::default()));
            }
        });
        use_context_provider(|| kind);
        crate::keyboard::use_defaults();
        rsx! { Router::<SecondaryRoute> {} }
    }

    #[component]
    fn SecondaryWindowContent() -> Element {
        let kind = use_context::<WindowKind>();

        let initial = bridge().sync_tx.borrow().clone();
        let initial_theme = theme_from(&initial.snapshot.settings);
        let initial_section = *bridge().section_tx.borrow();

        let mut data = use_signal(|| initial.snapshot);
        let mut gateway = use_signal(|| initial.gateway);
        let mut connected = use_signal(|| initial.connected);
        let mut outage = use_signal(|| initial.outage);
        let mut gateway_busy = use_signal(|| initial.gateway_busy);
        let mut gateway_generation = use_signal(|| initial.gateway_generation);
        let mut theme = use_signal(|| initial_theme);
        use_context_provider(|| theme);

        let busy = DialogBusy::new();
        use_context_provider(|| busy);
        let mut section_sig = use_signal(|| Some(initial_section));
        let mut appearance_sig = use_signal(|| kind == WindowKind::Appearance);
        let open = Open {
            appearance: appearance_sig,
            settings: section_sig,
            pending: use_signal(|| None),
            busy,
        };
        use_context_provider(|| open);

        let palette = use_signal(|| false);
        use_context_provider(|| crate::palette::Open(palette));
        let tasks = use_context_provider(crate::tasks::Tasks::new);
        let details = crate::conversation::Details::use_new();
        use_context_provider(|| details);
        let mut mode_prompts = use_signal(|| kind == WindowKind::ModePrompts);
        let opened = crate::tickets::Opened::use_new();
        use_context_provider(|| opened);
        let overlays = use_context_provider(|| {
            Overlays::new(open, mode_prompts, busy, palette, tasks, details).with_ticket(opened.0)
        });

        let mut setup = use_signal(|| false);
        let error = use_signal(|| None);
        let state = State {
            data,
            status: use_signal(String::new),
            error,
            outage,
            connected,
            gateway,
            gateway_busy,
            gateway_generation,
            loaded: use_signal(|| true),
            theme,
            appearance: open.appearance,
            setup,
            navigator: navigator(),
        };
        use_context_provider(|| state);
        use_context_provider(crate::conversation::Drafts::new);

        // Keep snapshot, gateway lifecycle report, and theme synced from the main window.
        use_future(move || async move {
            let mut rx = bridge().sync_tx.subscribe();
            let mut mirrored_busy = initial.gateway_busy;
            let mut apply = |latest: MainSync| {
                let next_theme = theme_from(&latest.snapshot.settings);
                if *theme.peek() != next_theme {
                    theme.set(next_theme);
                }
                if *data.peek() != latest.snapshot {
                    data.set(latest.snapshot);
                }
                if *gateway.peek() != latest.gateway {
                    gateway.set(latest.gateway);
                }
                if *connected.peek() != latest.connected {
                    connected.set(latest.connected);
                }
                if *outage.peek() != latest.outage {
                    outage.set(latest.outage);
                }
                // Never let a mirrored `None` clear a gateway action started in
                // this secondary window; only clear when the current busy state
                // came from the main window mirror.
                let current_busy = *gateway_busy.peek();
                let can_update_busy =
                    latest.gateway_busy.is_some() || current_busy == mirrored_busy;
                if can_update_busy && current_busy != latest.gateway_busy {
                    gateway_busy.set(latest.gateway_busy);
                }
                mirrored_busy = latest.gateway_busy;
                // Keep the local generation guard monotonic so mirrored updates
                // cannot roll back an in-flight secondary-window action.
                if latest.gateway_generation > *gateway_generation.peek() {
                    gateway_generation.set(latest.gateway_generation);
                }
            };
            // Apply the latest mirrored state once right after subscribing so an
            // update published between window setup and subscribe() is never missed.
            apply(rx.borrow_and_update().clone());
            while rx.changed().await.is_ok() {
                apply(rx.borrow_and_update().clone());
            }
        });

        // Keep Settings tab synced when the main window asks for a specific section.
        use_future(move || async move {
            if kind != WindowKind::Settings {
                return;
            }
            let mut rx = bridge().section_tx.subscribe();
            while rx.changed().await.is_ok() {
                let next = *rx.borrow_and_update();
                if *section_sig.peek() != Some(next) {
                    section_sig.set(Some(next));
                }
            }
        });

        // Notify main window when this OS window is closed via OS titlebar or Done.
        use_drop(move || {
            OPEN_WINDOWS.with(|map| {
                map.borrow_mut().remove(&kind);
            });
            // The main window may already have shut down; a dropped receiver is harmless.
            a206_core::Ignore::ignore(bridge().event_tx.send(WindowEvent::Closed(kind)));
        });

        let close_window = move || {
            if (busy.0)() > 0 {
                return;
            }
            if let Some(win) = try_consume_context::<dioxus::desktop::DesktopContext>() {
                win.close();
            }
        };

        // Forward cross-window destination requests (Appearance, Mode Prompts,
        // Task dialogs, Setup) from Settings to the main shell, and close this
        // OS window when its local overlay closes.
        use_effect(move || {
            if kind != WindowKind::Appearance && appearance_sig() {
                appearance_sig.set(false);
                a206_core::Ignore::ignore(bridge().event_tx.send(WindowEvent::OpenAppearance));
            }
            if kind != WindowKind::ModePrompts && mode_prompts() {
                mode_prompts.set(false);
                a206_core::Ignore::ignore(bridge().event_tx.send(WindowEvent::OpenModePrompts));
            }
            if let Some(task) = (tasks.open)() {
                tasks.close();
                a206_core::Ignore::ignore(bridge().event_tx.send(WindowEvent::OpenTask(task)));
            }
            if setup() {
                setup.set(false);
                a206_core::Ignore::ignore(bridge().event_tx.send(WindowEvent::OpenSetup));
            }
            let should_close = match kind {
                WindowKind::Settings => overlays.settings().is_none(),
                WindowKind::Appearance => !appearance_sig(),
                WindowKind::ModePrompts => !mode_prompts(),
            };
            if should_close
                && let Some(win) = try_consume_context::<dioxus::desktop::DesktopContext>()
            {
                win.close();
            }
        });

        let picked = theme();
        let active_section = overlays.settings().unwrap_or(SettingsSection::General);
        let active_error = if kind == WindowKind::ModePrompts {
            error()
        } else {
            None
        };

        rsx! {
            // Inline stylesheets in native secondary windows so the first paint
            // is styled immediately without waiting on async `dioxus://` fetches.
            style { {include_str!("../assets/app.css")} }
            FutureCss {
                theme: picked.theme(false),
                design: picked.design,
                palette: picked.palette,
                stylesheets: Stylesheets::Inline,
                field_text: FieldText::Host,
                div {
                    class: "a206-native-window",
                    tabindex: "-1",
                    onkeydown: move |event: KeyboardEvent| {
                        if event.key() == Key::Escape {
                            event.prevent_default();
                            close_window();
                        }
                    },
                    div { class: "a206-native-window__body",
                        if let Some(report) = active_error {
                            crate::error::ErrorNotice {
                                report,
                                title: "Could not save prompt".to_string(),
                                dismiss: move |()| {
                                    let mut slot = state.error;
                                    slot.set(None);
                                },
                            }
                        }
                        match kind {
                            WindowKind::Settings => rsx! {
                                crate::settings_hub::SettingsBody { section: active_section }
                            },
                            WindowKind::Appearance => rsx! {
                                Stack {
                                    h1 { "Appearance" }
                                    Text { tone: TextTone::Muted, "Choose a theme, palette, color scheme and contrast. Changes are saved as you choose." }
                                    crate::settings::AppearanceBody {}
                                }
                            },
                            WindowKind::ModePrompts => rsx! {
                                Stack {
                                    h1 { "Mode prompts" }
                                    Text { tone: TextTone::Muted, "The system prompt and default capabilities each conversation mode starts from." }
                                    crate::settings::ModePromptsEditor {}
                                }
                            },
                        }
                    }
                    footer { class: "a206-native-window__footer",
                        if (busy.0)() > 0 {
                            Text { tag: HtmlTag::Span, tone: TextTone::Muted, role: "status",
                                "Finish the active action before closing."
                            }
                        }
                        Button {
                            variant: ButtonVariant::Primary,
                            availability: Availability::enabled_when((busy.0)() == 0),
                            onclick: move |_| close_window(),
                            "Done"
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use a206_core::{ErrorKind, ErrorReport, GatewayInfo, GatewayPhase, GatewayReport};

        static TEST_LOCK: Mutex<()> = Mutex::new(());

        fn default_sync() -> MainSync {
            MainSync {
                snapshot: empty_snapshot(),
                gateway: None,
                connected: true,
                outage: None,
                gateway_busy: None,
                gateway_generation: 0,
            }
        }

        fn render_window(kind: WindowKind) -> String {
            let mut dom =
                VirtualDom::new_with_props(SecondaryWindowRoot, SecondaryWindowRootProps { kind });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        }

        #[test]
        fn secondary_settings_window_renders_every_section_without_panicking() {
            let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            sync_main(default_sync());
            for section in SettingsSection::ALL {
                bridge().section_tx.send_replace(section);
                let html = render_window(WindowKind::Settings);
                assert!(
                    html.contains("a206-native-window"),
                    "section {section:?} did not render native window container: {html}"
                );
                assert!(
                    html.contains("Done"),
                    "section {section:?} missing Done button"
                );
            }
        }

        #[test]
        fn secondary_appearance_window_renders_without_panicking() {
            let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            sync_main(default_sync());
            let html = render_window(WindowKind::Appearance);
            assert!(html.contains("a206-native-window"));
            assert!(html.contains("Appearance"));
        }

        #[test]
        fn secondary_mode_prompts_window_renders_without_panicking() {
            let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            sync_main(default_sync());
            let html = render_window(WindowKind::ModePrompts);
            assert!(html.contains("a206-native-window"));
            assert!(html.contains("Mode prompts"));
        }

        #[test]
        fn gateway_tab_reflects_running_work_and_draining_controls() {
            let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let mut info = GatewayInfo {
                pid: 4242,
                version: "0.1.0".to_string(),
                protocol: 1,
                uptime_seconds: 120,
                data_dir: "/tmp/a206-test".to_string(),
                active_runs: 1,
                active_downloads: 0,
                accepting_work: Some(true),
                vault_paired: Some(true),
                tool_defaults: true,
                build: Some("test-build".to_string()),
                active_background: 0,
                identity: None,
                model_sources: true,
                executable_replaced: false,
                pushes: false,
            };
            let report = GatewayReport::new(
                "local".to_string(),
                GatewayPhase::Running,
                Some(info.clone()),
                None,
            );
            sync_main(MainSync {
                gateway: Some(report),
                ..default_sync()
            });
            bridge().section_tx.send_replace(SettingsSection::Gateway);
            let html = render_window(WindowKind::Settings);
            assert!(
                html.contains("Restart when idle"),
                "expected Restart when idle button in Gateway tab: {html}"
            );

            info.accepting_work = Some(false);
            let draining =
                GatewayReport::new("local".to_string(), GatewayPhase::Running, Some(info), None)
                    .with_pending_restart(true);
            sync_main(MainSync {
                gateway: Some(draining),
                ..default_sync()
            });
            let html_draining = render_window(WindowKind::Settings);
            assert!(
                html_draining.contains("Cancel restart"),
                "expected Cancel restart button when draining: {html_draining}"
            );
        }

        #[test]
        fn mode_prompts_window_displays_rejected_save_error() {
            let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            sync_main(default_sync());
            let mut dom = VirtualDom::new_with_props(
                SecondaryWindowRoot,
                SecondaryWindowRootProps {
                    kind: WindowKind::ModePrompts,
                },
            );
            dom.rebuild_in_place();
            // Locate the State provided by SecondaryWindowContent and inject a save error.
            let mut found = false;
            for raw in 0..64 {
                let id = ScopeId(raw);
                if let Some(mut state) = dom.in_scope(id, try_consume_context::<State>) {
                    state.error.set(Some(ErrorReport::new(
                        ErrorKind::Unavailable,
                        "gateway is stopped",
                    )));
                    found = true;
                    break;
                }
            }
            assert!(found, "SecondaryWindowContent did not provide State");
            dom.render_immediate(&mut dioxus_core::NoOpMutations);
            let html = dioxus_ssr::render(&dom);
            assert!(
                html.contains("Could not save prompt"),
                "missing error notice heading: {html}"
            );
            assert!(
                html.contains("gateway is stopped"),
                "missing error message body: {html}"
            );
        }

        #[test]
        fn settings_shortcuts_forward_destination_events_to_main_window() {
            let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            sync_main(default_sync());
            bridge().section_tx.send_replace(SettingsSection::General);
            let mut rx = take_events_rx().expect("events rx available");
            // Drain any stale events from previous tests.
            while rx.try_recv().is_ok() {}

            let mut dom = VirtualDom::new_with_props(
                SecondaryWindowRoot,
                SecondaryWindowRootProps {
                    kind: WindowKind::Settings,
                },
            );
            dom.rebuild_in_place();
            dom.render_immediate(&mut dioxus_core::NoOpMutations);

            let mut overlays = None;
            for raw in 0..64 {
                let id = ScopeId(raw);
                if let Some(found) = dom.in_scope(id, try_consume_context::<Overlays>) {
                    overlays = Some(found);
                    break;
                }
            }
            let overlays = overlays.expect("SecondaryWindowContent provided Overlays");

            dom.in_scope(ScopeId::ROOT, || overlays.open_mode_prompts());
            dom.render_immediate(&mut dioxus_core::NoOpMutations);
            dom.render_immediate(&mut dioxus_core::NoOpMutations);
            let mut events = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
            assert!(
                events.contains(&WindowEvent::OpenModePrompts),
                "expected OpenModePrompts event, got {events:?}"
            );

            dom.in_scope(ScopeId::ROOT, || {
                overlays.open_task(crate::tasks::Task::Import);
            });
            dom.render_immediate(&mut dioxus_core::NoOpMutations);
            dom.render_immediate(&mut dioxus_core::NoOpMutations);
            events.clear();
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
            assert!(
                events.contains(&WindowEvent::OpenTask(crate::tasks::Task::Import)),
                "expected OpenTask(Import) event, got {events:?}"
            );
        }
    }
}

#[cfg(not(feature = "desktop"))]
mod imp {
    use super::{MainSync, WindowKind};
    use crate::overlays::SettingsSection;

    pub(crate) fn active() -> bool {
        false
    }
    pub(crate) fn secondary() -> bool {
        false
    }
    pub(crate) fn sync_main(_sync: MainSync) {}
    pub(crate) fn open_settings(_section: SettingsSection) {}
    pub(crate) fn open_appearance() {}
    pub(crate) fn open_mode_prompts() {}
    pub(crate) fn close(_kind: WindowKind) {}
    pub(crate) fn request_start_chat(_provider: uuid::Uuid, _model: Option<String>) -> bool {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn request_use_gateway(_name: String) -> bool {
        false
    }
}

#[cfg(feature = "desktop")]
pub(crate) use imp::take_events_rx;
// Switching gateways is offered only where the client holds a profile.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use imp::request_use_gateway;
pub(crate) use imp::{
    active, close, open_appearance, open_mode_prompts, open_settings, request_start_chat,
    secondary, sync_main,
};
