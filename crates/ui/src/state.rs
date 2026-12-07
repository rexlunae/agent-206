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
    /// The gateway is connected and not starting, stopping or switching, so
    /// it takes commands that create work.
    pub(crate) fn ready(&self) -> bool {
        (self.connected)() && self.gateway_busy.read().is_none()
    }
}
/// A value read from one conversation in the latest snapshot, recomputed when
/// the snapshot changes; `None` once the conversation is gone.
pub(crate) fn use_thread<T: PartialEq + 'static>(
    id: uuid::Uuid,
    read: impl Fn(&a206_core::Thread) -> T + 'static,
) -> Memo<Option<T>> {
    let state = use_context::<State>();
    use_memo(move || state.data.read().thread(id).map(&read))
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
        mcp_servers: vec![],
        jobs: vec![],
        extension_proposals: vec![],
        goals: vec![],
        work_items: vec![],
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
