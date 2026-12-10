//! Native OS secondary windows for major dialogs on Dioxus Desktop.
//!
//! On Web, TUI, and headless UI tests (`DesktopContext` absent), [`active`]
//! returns `false` and the application renders `fc-dioxus` HTML `<dialog>`
//! overlays instead. On Desktop, Settings, Appearance, and Mode Prompts open as
//! real OS-managed secondary windows sharing live gateway state.

/// Which top-level dialog a native desktop secondary window hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WindowKind {
    Settings,
    Appearance,
    ModePrompts,
}

#[cfg(feature = "desktop")]
mod imp {
    use super::WindowKind;
    use crate::{
        State,
        overlays::{DialogBusy, Open, Overlays, SettingsSection},
        state::{empty_snapshot, theme_from},
    };
    use a206_core::Snapshot;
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
        snapshot_tx: watch::Sender<Snapshot>,
        section_tx: watch::Sender<SettingsSection>,
        closed_tx: mpsc::UnboundedSender<WindowKind>,
        closed_rx: Mutex<Option<mpsc::UnboundedReceiver<WindowKind>>>,
    }

    fn bridge() -> &'static Bridge {
        static BRIDGE: OnceLock<Bridge> = OnceLock::new();
        BRIDGE.get_or_init(|| {
            let (snapshot_tx, _) = watch::channel(empty_snapshot());
            let (section_tx, _) = watch::channel(SettingsSection::General);
            let (closed_tx, closed_rx) = mpsc::unbounded_channel();
            Bridge {
                snapshot_tx,
                section_tx,
                closed_tx,
                closed_rx: Mutex::new(Some(closed_rx)),
            }
        })
    }

    /// True when running inside a real Dioxus Desktop window (never in Web, TUI, or tests).
    pub(crate) fn active() -> bool {
        try_consume_context::<dioxus::desktop::DesktopContext>().is_some()
    }

    /// Broadcast the main window's latest gateway snapshot to open secondary windows.
    pub(crate) fn sync_snapshot(snapshot: &Snapshot) {
        bridge().snapshot_tx.send_replace(snapshot.clone());
    }

    /// Take the receiver notified whenever a secondary OS window closes.
    pub(crate) fn take_closed_rx() -> Option<mpsc::UnboundedReceiver<WindowKind>> {
        bridge()
            .closed_rx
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
        rsx! { Router::<SecondaryRoute> {} }
    }

    #[component]
    fn SecondaryWindowContent() -> Element {
        let kind = use_context::<WindowKind>();

        let initial_snapshot = bridge().snapshot_tx.borrow().clone();
        let initial_theme = theme_from(&initial_snapshot.settings);
        let initial_section = *bridge().section_tx.borrow();

        let mut data = use_signal(|| initial_snapshot);
        let mut theme = use_signal(|| initial_theme);
        use_context_provider(|| theme);

        let busy = DialogBusy::new();
        use_context_provider(|| busy);
        let mut section_sig = use_signal(|| Some(initial_section));
        let open = Open {
            appearance: use_signal(|| kind == WindowKind::Appearance),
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
        let mode_prompts = use_signal(|| kind == WindowKind::ModePrompts);
        let opened = crate::tickets::Opened::use_new();
        use_context_provider(|| opened);
        let overlays = use_context_provider(|| {
            Overlays::new(open, mode_prompts, busy, palette, tasks, details).with_ticket(opened.0)
        });

        let state = State {
            data,
            status: use_signal(String::new),
            error: use_signal(|| None),
            outage: use_signal(|| None),
            connected: use_signal(|| true),
            gateway: use_signal(|| None),
            gateway_busy: use_signal(|| None),
            gateway_generation: use_signal(|| 0),
            loaded: use_signal(|| true),
            theme,
            appearance: open.appearance,
            setup: use_signal(|| false),
            navigator: navigator(),
        };
        use_context_provider(|| state);
        use_context_provider(crate::conversation::Drafts::new);

        // Keep snapshot and theme synced from the main window.
        use_future(move || async move {
            let mut rx = bridge().snapshot_tx.subscribe();
            while rx.changed().await.is_ok() {
                let latest = rx.borrow_and_update().clone();
                let next_theme = theme_from(&latest.settings);
                if *theme.peek() != next_theme {
                    theme.set(next_theme);
                }
                if *data.peek() != latest {
                    data.set(latest);
                }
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
            a206_core::Ignore::ignore(bridge().closed_tx.send(kind));
        });

        let close_window = move || {
            if (busy.0)() > 0 {
                return;
            }
            if let Some(win) = try_consume_context::<dioxus::desktop::DesktopContext>() {
                win.close();
            }
        };

        // Close this OS window if an inner control calls overlays.close_settings() etc.
        use_effect(move || {
            let should_close = match kind {
                WindowKind::Settings => overlays.settings().is_none(),
                WindowKind::Appearance => !(open.appearance)(),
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

        rsx! {
            document::Stylesheet { href: asset!("/assets/app.css") }
            FutureCss {
                theme: picked.theme(false),
                design: picked.design,
                palette: picked.palette,
                stylesheets: Stylesheets::Automatic,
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

        fn render_window(kind: WindowKind) -> String {
            let mut dom =
                VirtualDom::new_with_props(SecondaryWindowRoot, SecondaryWindowRootProps { kind });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        }

        #[test]
        fn secondary_settings_window_renders_every_section_without_panicking() {
            sync_snapshot(&empty_snapshot());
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
            sync_snapshot(&empty_snapshot());
            let html = render_window(WindowKind::Appearance);
            assert!(html.contains("a206-native-window"));
            assert!(html.contains("Appearance"));
        }

        #[test]
        fn secondary_mode_prompts_window_renders_without_panicking() {
            sync_snapshot(&empty_snapshot());
            let html = render_window(WindowKind::ModePrompts);
            assert!(html.contains("a206-native-window"));
            assert!(html.contains("Mode prompts"));
        }
    }
}

#[cfg(not(feature = "desktop"))]
mod imp {
    use super::WindowKind;
    use crate::overlays::SettingsSection;
    use a206_core::Snapshot;

    pub(crate) fn active() -> bool {
        false
    }
    pub(crate) fn sync_snapshot(_snapshot: &Snapshot) {}
    pub(crate) fn open_settings(_section: SettingsSection) {}
    pub(crate) fn open_appearance() {}
    pub(crate) fn open_mode_prompts() {}
    pub(crate) fn close(_kind: WindowKind) {}
}

#[cfg(feature = "desktop")]
pub(crate) use imp::take_closed_rx;
pub(crate) use imp::{
    active, close, open_appearance, open_mode_prompts, open_settings, sync_snapshot,
};
