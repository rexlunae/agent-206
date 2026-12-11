//! Shell-level overlay coordination (Settings, Mode prompts, Appearance, Tasks)
//! and legacy URL interception so configuration surfaces open as modal dialogs
//! over the active workspace without losing page or conversation state.
use crate::{
    conversation,
    route::Route,
    tasks::{Task, Tasks},
};
use dioxus::history::History;
use fc_dioxus::prelude::*;
use std::{rc::Rc, sync::Arc};

/// One section of the tabbed Settings dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SettingsSection {
    General,
    Connections,
    Messengers,
    Joshua,
    Tools,
    Security,
    Gateway,
}

impl SettingsSection {
    pub(crate) const ALL: [Self; 7] = [
        Self::General,
        Self::Connections,
        Self::Messengers,
        Self::Joshua,
        Self::Tools,
        Self::Security,
        Self::Gateway,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Connections => "connections",
            Self::Messengers => "messengers",
            Self::Joshua => "joshua",
            Self::Tools => "tools",
            Self::Security => "security",
            Self::Gateway => "gateway",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|section| section.id() == id)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Connections => "Connections",
            Self::Messengers => "Messengers",
            Self::Joshua => "Joshua",
            Self::Tools => "Commands & git",
            Self::Security => "Security",
            Self::Gateway => "Gateway",
        }
    }

    pub(crate) fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Settings,
            Self::Connections => IconName::Link,
            Self::Messengers => IconName::Send,
            Self::Joshua => IconName::Terminal,
            Self::Tools => IconName::GitBranch,
            Self::Security => IconName::Lock,
            Self::Gateway => IconName::Globe,
        }
    }

    pub(crate) fn from_route(route: &Route) -> Option<Self> {
        match route {
            Route::Settings {} => Some(Self::General),
            Route::Providers {} => Some(Self::Connections),
            Route::Messengers {} => Some(Self::Messengers),
            Route::Joshua {} => Some(Self::Joshua),
            Route::Tools {} => Some(Self::Tools),
            Route::Security {} => Some(Self::Security),
            Route::Gateway {} => Some(Self::Gateway),
            _ => None,
        }
    }
}

/// Overlay requested by an initial deep link before the workspace becomes
/// navigable (for example, while sign-in or gateway setup is shown).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pending {
    Appearance,
    Settings(SettingsSection),
}

/// Signals created before the router mounts so `OverlayNavigation` can update
/// them on history changes and `Shell` can bind them into [`Overlays`].
#[derive(Clone, Copy)]
pub(crate) struct Open {
    pub(crate) appearance: Signal<bool>,
    pub(crate) settings: Signal<Option<SettingsSection>>,
    pub(crate) pending: Signal<Option<Pending>>,
    pub(crate) busy: DialogBusy,
}

/// Counts active child modals or in-flight async requests inside `SettingsDialog`
/// so closing or switching tabs cannot drop a pending operation.
#[derive(Clone, Copy)]
pub(crate) struct DialogBusy(pub(crate) Signal<usize>);

impl DialogBusy {
    pub(crate) fn new() -> Self {
        Self(Signal::new(0))
    }

    pub(crate) fn is_busy(self) -> bool {
        *self.0.peek() > 0
    }

    pub(crate) fn is_busy_reactive(self) -> bool {
        (self.0)() > 0
    }

    /// Hold the busy lock while `active` is true, releasing on `false` or drop.
    #[allow(dead_code)]
    pub(crate) fn use_guard(active: bool) {
        let busy = try_use_context::<Self>();
        let mut held = use_hook(|| CopyValue::new(false));
        use_effect(use_reactive!(|active| {
            if let Some(mut busy) = busy {
                if active && !*held.peek() {
                    held.set(true);
                    *busy.0.write() += 1;
                } else if !active && *held.peek() {
                    held.set(false);
                    let next = busy.0.peek().saturating_sub(1);
                    busy.0.set(next);
                }
            }
        }));
        use_drop(move || {
            if let Some(mut busy) = busy
                && *held.peek()
            {
                held.set(false);
                let next = busy.0.peek().saturating_sub(1);
                if let Ok(mut slot) = busy.0.try_write() {
                    *slot = next;
                }
            }
        });
    }
}

/// Shell-level overlay coordinator provided via Dioxus context.
#[derive(Clone, Copy)]
pub(crate) struct Overlays {
    appearance: Signal<bool>,
    settings: Signal<Option<SettingsSection>>,
    mode_prompts: Signal<bool>,
    busy: DialogBusy,
    palette: Signal<bool>,
    tasks: Tasks,
    details: conversation::Details,
    /// The ticket whose dialog is open, where the shell shows tickets.
    ticket: Option<Signal<Option<uuid::Uuid>>>,
}

#[allow(dead_code)]
impl Overlays {
    pub(crate) fn new(
        open: Open,
        mode_prompts: Signal<bool>,
        busy: DialogBusy,
        palette: Signal<bool>,
        tasks: Tasks,
        details: conversation::Details,
    ) -> Self {
        Self {
            appearance: open.appearance,
            settings: open.settings,
            mode_prompts,
            busy,
            palette,
            tasks,
            details,
            ticket: None,
        }
    }

    /// These overlays with the shell's ticket dialog among them.
    pub(crate) fn with_ticket(mut self, ticket: Signal<Option<uuid::Uuid>>) -> Self {
        self.ticket = Some(ticket);
        self
    }

    /// Closes the ticket dialog, if one is open.
    pub(crate) fn close_ticket(self) {
        if let Some(mut ticket) = self.ticket
            && ticket.peek().is_some()
        {
            ticket.set(None);
        }
    }

    pub(crate) fn listener() -> Option<Self> {
        try_use_context::<Self>()
    }

    pub(crate) fn settings(self) -> Option<SettingsSection> {
        (self.settings)()
    }

    pub(crate) fn mode_prompts(self) -> bool {
        (self.mode_prompts)()
    }

    pub(crate) fn appearance(self) -> bool {
        (self.appearance)()
    }

    pub(crate) fn settings_busy(self) -> bool {
        self.busy.is_busy_reactive()
    }

    pub(crate) fn settings_is_open(self) -> bool {
        self.settings.peek().is_some()
    }

    pub(crate) fn settings_is_busy(self) -> bool {
        self.busy.is_busy()
    }

    pub(crate) fn any_modal_open(self) -> bool {
        *self.appearance.peek()
            || self.settings.peek().is_some()
            || *self.mode_prompts.peek()
            || self.tasks.current().is_some()
            || self.details.open.peek().is_some()
            || self.ticket.is_some_and(|ticket| ticket.peek().is_some())
    }

    /// Reactive counterpart to [`Self::any_modal_open`] for components that
    /// must re-render when sibling modals open or close. Independent of `State::data`.
    pub(crate) fn any_modal_open_reactive(self) -> bool {
        (self.appearance)()
            || (self.settings)().is_some()
            || (self.mode_prompts)()
            || (self.palette)()
            || (self.tasks.open)().is_some()
            || (self.details.open)().is_some()
            || self.ticket.is_some_and(|ticket| ticket().is_some())
    }

    fn close_siblings(mut self) {
        if *self.palette.peek() {
            self.palette.set(false);
        }
        if self.details.open.peek().is_some() {
            self.details.open.set(None);
        }
        self.close_ticket();
    }

    pub(crate) fn open_settings(mut self, section: SettingsSection) {
        if self.busy.is_busy() {
            return;
        }
        self.close_siblings();
        if *self.appearance.peek() {
            self.appearance.set(false);
        }
        if *self.mode_prompts.peek() {
            self.mode_prompts.set(false);
        }
        if self.tasks.current().is_some() {
            self.tasks.close();
        }
        if *self.settings.peek() != Some(section) {
            self.settings.set(Some(section));
        }
    }

    pub(crate) fn open_mode_prompts(mut self) {
        if self.busy.is_busy() {
            return;
        }
        self.close_siblings();
        if *self.appearance.peek() {
            self.appearance.set(false);
        }
        if self.settings.peek().is_some() {
            self.settings.set(None);
        }
        if self.tasks.current().is_some() {
            self.tasks.close();
        }
        if !*self.mode_prompts.peek() {
            self.mode_prompts.set(true);
        }
    }

    pub(crate) fn open_appearance(mut self) {
        if self.busy.is_busy() {
            return;
        }
        self.close_siblings();
        if self.settings.peek().is_some() {
            self.settings.set(None);
        }
        if *self.mode_prompts.peek() {
            self.mode_prompts.set(false);
        }
        if self.tasks.current().is_some() {
            self.tasks.close();
        }
        if !*self.appearance.peek() {
            self.appearance.set(true);
        }
    }

    pub(crate) fn open_task(mut self, task: Task) {
        if self.busy.is_busy() {
            return;
        }
        self.close_siblings();
        if *self.appearance.peek() {
            self.appearance.set(false);
        }
        if self.settings.peek().is_some() {
            self.settings.set(None);
        }
        if *self.mode_prompts.peek() {
            self.mode_prompts.set(false);
        }
        self.tasks.open_direct(task);
    }

    pub(crate) fn close_settings(mut self) {
        if self.busy.is_busy() {
            return;
        }
        if self.settings.peek().is_some() {
            self.settings.set(None);
        }
    }

    pub(crate) fn close_mode_prompts(mut self) {
        if *self.mode_prompts.peek() {
            self.mode_prompts.set(false);
        }
    }

    pub(crate) fn close_appearance(mut self) {
        if *self.appearance.peek() {
            self.appearance.set(false);
        }
    }

    pub(crate) fn close_all(mut self) {
        self.close_siblings();
        if *self.appearance.peek() {
            self.appearance.set(false);
        }
        if self.settings.peek().is_some() {
            self.settings.set(None);
        }
        if *self.mode_prompts.peek() {
            self.mode_prompts.set(false);
        }
        if self.tasks.current().is_some() {
            self.tasks.close();
        }
    }
}

fn overlay_for_path(path: &str) -> Option<Pending> {
    let route = path.parse::<Route>().ok()?;
    if matches!(route, Route::Appearance {}) {
        Some(Pending::Appearance)
    } else {
        SettingsSection::from_route(&route).map(Pending::Settings)
    }
}

/// Install the overlay history interceptor before `Router::<Route>` mounts.
pub(crate) fn use_navigation() {
    let appearance = use_signal(|| false);
    let settings = use_signal(|| None::<SettingsSection>);
    let mut pending = use_signal(|| None::<Pending>);
    let busy = use_hook(DialogBusy::new);
    let (host_navigation, host_events) = use_hook(|| {
        let (context, events) = dioxus::dioxus_core::ReactiveContext::new();
        (
            Arc::new(context),
            Arc::new(std::sync::Mutex::new(Some(events))),
        )
    });
    let appearance_loop = appearance;
    let settings_loop = settings;
    use_future(move || {
        let mut appearance = appearance_loop;
        let mut settings = settings_loop;
        let host_events = Arc::clone(&host_events);
        async move {
            use futures_util::StreamExt;
            let Some(mut host_events) = host_events.lock().ok().and_then(|mut slot| slot.take())
            else {
                return;
            };
            while host_events.next().await.is_some() {
                appearance.set(false);
                settings.set(None);
            }
        }
    });
    let history_events = Arc::clone(&host_navigation);
    let history = use_hook(move || {
        let inner = dioxus::history::history();
        if let Some(target) = overlay_for_path(&inner.current_route()) {
            inner.replace(Route::Workspace {}.to_string());
            pending.set(Some(target));
        }
        let history = Rc::new(OverlayNavigation {
            inner,
            appearance,
            settings,
            busy,
            host_navigation: history_events,
        }) as Rc<dyn History>;
        dioxus::dioxus_core::provide_root_context(history.clone());
        history
    });
    use_context_provider(|| Open {
        appearance,
        settings,
        pending,
        busy,
    });
    use_context_provider(|| history);
}

pub(crate) fn use_open_pending(navigable: bool) {
    let open = use_context::<Open>();
    let mut appearance = open.appearance;
    let mut settings = open.settings;
    let mut pending = open.pending;
    use_effect(use_reactive!(|navigable| {
        let target = *pending.peek();
        if navigable && let Some(target) = target {
            pending.set(None);
            match target {
                Pending::Appearance => appearance.set(true),
                Pending::Settings(section) => settings.set(Some(section)),
            }
        }
    }));
}

struct OverlayNavigation {
    inner: Rc<dyn History>,
    appearance: Signal<bool>,
    settings: Signal<Option<SettingsSection>>,
    busy: DialogBusy,
    host_navigation: Arc<dioxus::dioxus_core::ReactiveContext>,
}

impl OverlayNavigation {
    fn close(&self) {
        if *self.appearance.peek() {
            let mut appearance = self.appearance;
            appearance.set(false);
        }
        if self.settings.peek().is_some() {
            let mut settings = self.settings;
            settings.set(None);
        }
    }

    fn apply(&self, target: Pending) {
        if self.busy.is_busy() {
            return;
        }
        match target {
            Pending::Appearance => {
                if self.settings.peek().is_some() {
                    let mut settings = self.settings;
                    settings.set(None);
                }
                if !*self.appearance.peek() {
                    let mut appearance = self.appearance;
                    appearance.set(true);
                }
            }
            Pending::Settings(section) => {
                if *self.appearance.peek() {
                    let mut appearance = self.appearance;
                    appearance.set(false);
                }
                if *self.settings.peek() != Some(section) {
                    let mut settings = self.settings;
                    settings.set(Some(section));
                }
            }
        }
    }
}

impl History for OverlayNavigation {
    fn current_route(&self) -> String {
        self.inner.current_route()
    }
    fn current_prefix(&self) -> Option<String> {
        self.inner.current_prefix()
    }
    fn can_go_back(&self) -> bool {
        self.inner.can_go_back()
    }
    fn can_go_forward(&self) -> bool {
        self.inner.can_go_forward()
    }
    fn go_back(&self) {
        self.close();
        self.inner.go_back();
    }
    fn go_forward(&self) {
        self.close();
        self.inner.go_forward();
    }
    fn push(&self, route: String) {
        if let Some(target) = overlay_for_path(&route) {
            self.apply(target);
        } else {
            self.close();
            self.inner.push(route);
        }
    }
    fn replace(&self, route: String) {
        if let Some(target) = overlay_for_path(&route) {
            self.apply(target);
        } else {
            self.close();
            self.inner.replace(route);
        }
    }
    fn external(&self, url: String) -> bool {
        self.inner.external(url)
    }
    fn updater(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        let host_navigation = Arc::clone(&self.host_navigation);
        self.inner.updater(Arc::new(move || {
            host_navigation.mark_dirty();
            callback();
        }));
    }
    fn include_prevent_default(&self) -> bool {
        self.inner.include_prevent_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dioxus::history::MemoryHistory;
    use std::collections::HashSet;

    #[test]
    fn settings_sections_have_unique_ids_labels_and_icons() {
        let mut ids = HashSet::new();
        let mut labels = HashSet::new();
        let mut icons = HashSet::new();
        for section in SettingsSection::ALL {
            let id = section.id();
            assert!(!id.is_empty(), "{section:?} has empty id");
            assert_eq!(SettingsSection::from_id(id), Some(section));
            assert!(ids.insert(id), "duplicate id {id}");
            assert!(labels.insert(section.label()), "duplicate label");
            assert!(
                icons.insert(section.icon()),
                "duplicate icon for {section:?}"
            );
        }
        assert_eq!(SettingsSection::from_id("unknown"), None);
        for (route, expected) in [
            (Route::Settings {}, SettingsSection::General),
            (Route::Providers {}, SettingsSection::Connections),
            (Route::Messengers {}, SettingsSection::Messengers),
            (Route::Joshua {}, SettingsSection::Joshua),
            (Route::Tools {}, SettingsSection::Tools),
            (Route::Security {}, SettingsSection::Security),
            (Route::Gateway {}, SettingsSection::Gateway),
        ] {
            assert_eq!(SettingsSection::from_route(&route), Some(expected));
        }
        assert_eq!(SettingsSection::from_route(&Route::Workspace {}), None);
    }

    #[test]
    fn legacy_settings_and_appearance_urls_intercept_without_history_loops() {
        let dom = VirtualDom::new(|| rsx! {});
        let history = Rc::new(MemoryHistory::with_initial_path("/connections"));
        let (open, nav) = dom.in_scope(ScopeId::ROOT, || {
            let appearance = Signal::new(false);
            let settings = Signal::new(None::<SettingsSection>);
            let mut pending = Signal::new(None::<Pending>);
            if let Some(target) = overlay_for_path(&history.current_route()) {
                history.replace(Route::Workspace {}.to_string());
                pending.set(Some(target));
            }
            let (context, _events) = dioxus::dioxus_core::ReactiveContext::new();
            let busy = DialogBusy::new();
            let nav = OverlayNavigation {
                inner: history.clone() as Rc<dyn History>,
                appearance,
                settings,
                busy,
                host_navigation: Arc::new(context),
            };
            (
                Open {
                    appearance,
                    settings,
                    pending,
                    busy,
                },
                nav,
            )
        });
        assert_eq!(history.current_route(), "/");
        assert_eq!(
            (open.pending)(),
            Some(Pending::Settings(SettingsSection::Connections))
        );
        // In-app push to /settings/security opens Security without pushing history.
        nav.push("/settings/security".to_owned());
        assert_eq!((open.settings)(), Some(SettingsSection::Security));
        assert_eq!(history.current_route(), "/");
        // While DialogBusy is held, same-workspace legacy route pushes cannot switch tabs.
        let mut busy_sig = open.busy.0;
        dom.in_scope(ScopeId::ROOT, || busy_sig.set(1));
        nav.push("/connections".to_owned());
        assert_eq!(
            (open.settings)(),
            Some(SettingsSection::Security),
            "busy lock must block legacy-route tab switch"
        );
        dom.in_scope(ScopeId::ROOT, || busy_sig.set(0));
        // Pushing a normal page closes the overlay and navigates.
        nav.push("/projects".to_owned());
        assert_eq!((open.settings)(), None);
        assert_eq!(history.current_route(), "/projects");
        // Opening Appearance and going back closes the overlay cleanly.
        nav.push("/settings/appearance".to_owned());
        assert!((open.appearance)());
        assert_eq!(history.current_route(), "/projects");
        nav.go_back();
        assert!(!(open.appearance)());
        assert_eq!(history.current_route(), "/");
    }

    #[test]
    fn busy_lock_blocks_close_and_tab_switch_until_released() {
        let dom = VirtualDom::new(|| rsx! {});
        dom.in_scope(ScopeId::ROOT, || {
            let mut busy = DialogBusy::new();
            let open = Open {
                appearance: Signal::new(false),
                settings: Signal::new(None),
                pending: Signal::new(None),
                busy,
            };
            let overlays = Overlays::new(
                open,
                Signal::new(false),
                busy,
                Signal::new(false),
                Tasks::new(),
                conversation::Details {
                    open: Signal::new(None),
                    expanded: Signal::new(false),
                },
            );
            overlays.open_settings(SettingsSection::Connections);
            assert_eq!(overlays.settings(), Some(SettingsSection::Connections));
            busy.0.set(1);
            // Busy lock blocks tab switching and closing.
            overlays.open_settings(SettingsSection::Security);
            assert_eq!(overlays.settings(), Some(SettingsSection::Connections));
            overlays.close_settings();
            assert_eq!(overlays.settings(), Some(SettingsSection::Connections));
            // Releasing allows both.
            busy.0.set(0);
            overlays.open_settings(SettingsSection::Security);
            assert_eq!(overlays.settings(), Some(SettingsSection::Security));
            overlays.close_settings();
            assert_eq!(overlays.settings(), None);
        });
    }

    #[test]
    fn opening_one_overlay_closes_others() {
        let dom = VirtualDom::new(|| rsx! {});
        dom.in_scope(ScopeId::ROOT, || {
            let busy = DialogBusy::new();
            let open = Open {
                appearance: Signal::new(false),
                settings: Signal::new(None),
                pending: Signal::new(None),
                busy,
            };
            let tasks = Tasks::new();
            let palette = Signal::new(true);
            let details = conversation::Details {
                open: Signal::new(Some(uuid::Uuid::new_v4())),
                expanded: Signal::new(false),
            };
            let overlays = Overlays::new(open, Signal::new(false), busy, palette, tasks, details);
            overlays.open_settings(SettingsSection::General);
            assert_eq!(overlays.settings(), Some(SettingsSection::General));
            assert!(!palette());
            assert!(details.open.read().is_none());
            assert!(overlays.any_modal_open());

            overlays.open_mode_prompts();
            assert!(overlays.mode_prompts());
            assert_eq!(overlays.settings(), None);

            overlays.open_appearance();
            assert!(overlays.appearance());
            assert!(!overlays.mode_prompts());

            overlays.open_task(Task::Import);
            assert_eq!((tasks.open)(), Some(Task::Import));
            assert!(!overlays.appearance());
            assert!(overlays.any_modal_open());

            overlays.close_all();
            assert!(!overlays.any_modal_open());
            assert_eq!((tasks.open)(), None);
        });
    }

    #[test]
    fn an_open_ticket_counts_as_a_modal_and_closes_with_the_others() {
        let dom = VirtualDom::new(|| rsx! {});
        dom.in_scope(ScopeId::ROOT, || {
            let busy = DialogBusy::new();
            let open = Open {
                appearance: Signal::new(false),
                settings: Signal::new(None),
                pending: Signal::new(None),
                busy,
            };
            let details = conversation::Details {
                open: Signal::new(None),
                expanded: Signal::new(false),
            };
            let ticket = Signal::new(Some(uuid::Uuid::new_v4()));
            let overlays = Overlays::new(
                open,
                Signal::new(false),
                busy,
                Signal::new(false),
                Tasks::new(),
                details,
            )
            .with_ticket(ticket);
            // The menu bar and palette see it, so nothing opens over it.
            assert!(overlays.any_modal_open());
            // Settings opened anyway (from a link) take its place.
            overlays.open_settings(SettingsSection::General);
            assert!(ticket.read().is_none());
            overlays.close_all();
            assert!(!overlays.any_modal_open());
        });
    }
}
