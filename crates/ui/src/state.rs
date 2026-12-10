//! The client's shared state: the latest snapshot and the connection's
//! status, provided to every page by the shell.
use a206_core::{ErrorReport, GatewayAction, GatewayReport, Settings, Snapshot};
use dioxus::router::Navigator;
use fc_dioxus::prelude::*;
#[derive(Clone, Copy)]
pub(crate) struct State {
    pub(crate) data: Signal<Snapshot>,
    pub(crate) navigator: Navigator,
    pub(crate) loaded: Signal<bool>,
    pub(crate) status: Signal<String>,
    pub(crate) error: Signal<Option<ErrorReport>>,
    pub(crate) outage: Signal<Option<ErrorReport>>,
    pub(crate) connected: Signal<bool>,
    pub(crate) gateway: Signal<Option<GatewayReport>>,
    pub(crate) gateway_busy: Signal<Option<GatewayAction>>,
    pub(crate) gateway_generation: Signal<u64>,
    pub(crate) theme: Signal<ThemeChoice>,
    /// A workspace overlay; opening appearance never changes the content route.
    pub(crate) appearance: Signal<bool>,
    /// First-time (or changed) gateway setup is showing instead of the workspace.
    pub(crate) setup: Signal<bool>,
    /// A server opened to other devices is asking this browser to sign in.
    #[cfg(target_arch = "wasm32")]
    pub(crate) sign_in: Signal<bool>,
}
impl State {
    /// Save the gateway's settings with `change` applied to those of the
    /// latest snapshot.
    pub(crate) fn save_settings(self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.data.read().settings.clone();
        change(&mut settings);
        crate::dispatch(self, a206_core::Command::SaveSettings(Box::new(settings)));
    }
    /// The same for a form that waits for the answer: `saving` tells the form
    /// whether the gateway took the change or why it did not.
    pub(crate) fn save_settings_for(
        self,
        saving: crate::Saving,
        change: impl FnOnce(&mut Settings),
    ) {
        let mut settings = self.data.read().settings.clone();
        change(&mut settings);
        crate::submit(
            self,
            a206_core::Command::SaveSettings(Box::new(settings)),
            saving,
        );
    }
    /// The gateway is connected and not starting, stopping or switching, so
    /// it takes commands that create work.
    pub(crate) fn ready(&self) -> bool {
        (self.connected)() && self.gateway_busy.read().is_none()
    }
}
/// A value read from the latest snapshot, recomputed when the snapshot
/// changes. Its readers re-render only when the value itself changes.
///
/// Components read the snapshot through this or [`use_thread`], never through
/// `State::data` while rendering: a component that reads `data` renders again
/// on every change to any conversation, which while a reply streams is every
/// few hundred milliseconds, and renders its children with it.
pub(crate) fn use_snapshot<T: PartialEq + 'static>(
    read: impl Fn(&Snapshot) -> T + 'static,
) -> Memo<T> {
    let state = use_context::<State>();
    use_memo(move || read(&state.data.read()))
}
/// A value read from one conversation in the latest snapshot, recomputed when
/// the snapshot or `id` changes; `None` once the conversation is gone.
pub(crate) fn use_thread<T: PartialEq + 'static>(
    id: uuid::Uuid,
    read: impl Fn(&a206_core::Thread) -> T + 'static,
) -> Memo<Option<T>> {
    use_thread_with(id, move |thread, _| read(thread))
}
/// [`use_thread`] for a value that also reads the rest of the snapshot, such
/// as the conversation's model in its provider's catalog.
pub(crate) fn use_thread_with<T: PartialEq + 'static>(
    id: uuid::Uuid,
    read: impl Fn(&a206_core::Thread, &Snapshot) -> T + 'static,
) -> Memo<Option<T>> {
    let state = use_context::<State>();
    use_memo(use_reactive!(|id| {
        let snapshot = state.data.read();
        snapshot.thread(id).map(|thread| read(thread, &snapshot))
    }))
}
/// `thread` without its messages, for a component that shows a conversation
/// but not its transcript. Messages change with every streamed token, and a
/// component given them renders again with each one; the composer, the
/// inspector and the workspace header take this instead.
pub(crate) fn without_messages(thread: &a206_core::Thread) -> a206_core::Thread {
    a206_core::Thread {
        messages: Vec::new(),
        ..thread.clone()
    }
}
pub(crate) fn empty_snapshot() -> Snapshot {
    Snapshot {
        settings: Settings::default(),
        threads: vec![],
        projects: vec![],
        catalogs: vec![],
        downloads: vec![],
        plugins: vec![],
        messengers: vec![],
        last_event: 0,
        managed_joshua_provider: None,
        joshua_instances: vec![],
        mcp_servers: vec![],
        jobs: vec![],
        extension_proposals: vec![],
        goals: vec![],
        work_items: vec![],
        staffing: vec![],
    }
}
pub(crate) fn theme_from(settings: &Settings) -> ThemeChoice {
    let design = Design::ALL
        .iter()
        .copied()
        .find(|d| d.as_str() == settings.theme_design)
        .unwrap_or(Design::Helix);
    let mut choice = ThemeChoice::from_design(design);
    if let Some(name) = &settings.theme_palette {
        choice.palette = Palette::ALL
            .iter()
            .copied()
            .find(|p| p.as_str() == name)
            .unwrap_or(design.palette());
    }
    choice.scheme = match settings.theme_scheme.as_str() {
        "light" => Scheme::Light,
        "dark" => Scheme::Dark,
        _ => Scheme::System,
    };
    choice.contrast = if settings.theme_contrast == "high" {
        Contrast::High
    } else {
        Contrast::System
    };
    choice
}
/// A snapshot that tests render pages with, as if the gateway had sent it.
/// It stands in for the gateway: the shell polls none, and commands fail at
/// once as if none were reachable, so a test that runs the app's tasks never
/// starts one.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct Preloaded(pub(crate) Snapshot);
#[cfg(test)]
pub(crate) fn preloaded() -> Option<Snapshot> {
    try_consume_context::<Preloaded>().map(|preloaded| preloaded.0)
}
#[cfg(not(test))]
pub(crate) fn preloaded() -> Option<Snapshot> {
    None
}
/// What a test answers commands with in place of the gateway, for a page
/// that reads what the snapshot does not hold. A command it does not answer
/// fails as every command does under a [`Preloaded`] snapshot.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct Answers(pub(crate) std::rc::Rc<dyn Fn(&a206_core::Command) -> Answer>);
/// A test's answer to one command, if it has one.
#[cfg(test)]
type Answer = Option<a206_core::Reply>;
#[cfg(test)]
pub(crate) fn answer(command: &a206_core::Command) -> Option<a206_core::Reply> {
    try_consume_context::<Answers>().and_then(|answers| (answers.0)(command))
}
/// Whether a test's [`Preloaded`] snapshot stands in for the gateway.
#[cfg(test)]
pub(crate) fn gateway_stand_in() -> bool {
    try_consume_context::<Preloaded>().is_some()
}
#[cfg(not(test))]
pub(crate) fn gateway_stand_in() -> bool {
    false
}
/// The context of type `T` that a component of `dom` provides, for a test to
/// read or change what a page shares below the root, such as the shell's
/// state.
#[cfg(test)]
pub(crate) fn provided<T: Clone + 'static>(dom: &VirtualDom) -> Option<T> {
    (0..10_000)
        .map(ScopeId)
        .filter(|scope| dom.get_scope(*scope).is_some())
        .find_map(|scope| dom.in_scope(scope, try_consume_context::<T>))
}
