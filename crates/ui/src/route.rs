//! Shared, typed navigation. Thread identity and split view have a single source of truth.
// Routable emits an unreachable fallback in its generated route parser.
#![allow(unreachable_code)]

use crate::{
    PageFrame, Shell,
    activity::Activity,
    agents::Agent,
    conversation::{Area as ChatArea, Start as Conversations, Workspace as Chat},
    graphs::Graphs,
    imports::Imports,
    inbox::Inbox,
    memory::Memory,
    operations::Work,
    overlays::SettingsSection,
    pages::{Documents, Downloads, Extensions, Models, Overview as Workspace, Projects},
    running::Running,
    schedules::Schedules,
    settings::{Appearance, Prompts},
    settings_hub::OpenSettings,
    welcome::Welcome,
};
use a206_core::app::Place;
use fc_dioxus::prelude::*;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Routable)]
pub(crate) enum Route {
    #[layout(Shell)]
    #[route("/")]
    Workspace {},
    /// The Chat area lists every conversation beside the one that is open.
    #[layout(ChatArea)]
    #[route("/conversations")]
    Conversations {},
    /// `message` asks the first column to show one message, for example a
    /// search result.
    /// `gateway` names the profile's gateway the conversation is on, so a
    /// link opens it there and never on another (GW-024).
    #[route("/conversations/:id?:split&:message&:gateway")]
    Chat {
        id: Uuid,
        split: Option<Columns>,
        message: Option<Uuid>,
        gateway: Option<crate::gateway_link::GatewayLink>,
    },
    #[end_layout]
    #[route("/projects")]
    Projects {},
    #[route("/work?:project")]
    Work { project: Option<Uuid> },
    #[route("/activity")]
    Activity {},
    #[route("/running")]
    Running {},
    #[route("/waiting")]
    Inbox {},
    #[route("/models")]
    Models {},
    #[route("/downloads")]
    Downloads {},
    #[route("/extensions")]
    Extensions {},
    #[route("/documents")]
    Documents {},
    #[route("/memory?:project")]
    Memory { project: Option<Uuid> },
    #[route("/schedules")]
    Schedules {},
    /// Decision graphs agents saved, with their runs (GRF-060).
    #[route("/graphs")]
    Graphs {},
    /// Where this page lived as "Agent modes"; saved links still open it.
    #[redirect("/settings/modes", || Route::Prompts {})]
    #[route("/agents")]
    Prompts {},
    /// One agent: what it is, where it works and its queue.
    #[route("/agents/:id?:gateway")]
    Agent {
        id: String,
        gateway: Option<crate::gateway_link::GatewayLink>,
    },
    /// Dialog-backed legacy addresses: intercepted by `OverlayNavigation` and
    /// also handled by fallback components if reached directly.
    #[route("/settings/appearance")]
    Appearance {},
    #[route("/settings")]
    Settings {},
    #[route("/gateway")]
    Gateway {},
    #[route("/connections")]
    Providers {},
    #[route("/messengers")]
    Messengers {},
    #[route("/joshua")]
    Joshua {},
    #[route("/settings/tools")]
    Tools {},
    #[route("/settings/security")]
    Security {},
    #[route("/settings/import")]
    Imports {},
    #[route("/welcome")]
    Welcome {},
    #[route("/:..segments")]
    NotFound { segments: Vec<String> },
}

impl Route {
    /// A conversation on the gateway in use, named in the link so it opens
    /// there and never on another (GW-024).
    pub(crate) fn chat(id: Uuid) -> Self {
        Route::Chat {
            id,
            split: None,
            message: None,
            gateway: crate::gateway_link::GatewayLink::here(),
        }
    }
    /// An agent on the gateway in use, named in the link likewise.
    pub(crate) fn agent(id: impl Into<String>) -> Self {
        Route::Agent {
            id: id.into(),
            gateway: crate::gateway_link::GatewayLink::here(),
        }
    }
}
/// Places agents name (docs/spec/app.md) and the routes that show them.
impl Route {
    /// The route that shows `place`; `id` names the conversation, agent or
    /// project a place needs. `None` when the place needs an ID that is
    /// missing or malformed.
    pub(crate) fn of_place(place: Place, id: Option<&str>) -> Option<Self> {
        let project = || -> Option<Option<Uuid>> {
            match id {
                None => Some(None),
                Some(id) => id.parse().ok().map(Some),
            }
        };
        Some(match place {
            Place::Home => Self::Workspace {},
            Place::Conversations => Self::Conversations {},
            Place::Conversation => Self::chat(id?.parse().ok()?),
            Place::Waiting => Self::Inbox {},
            Place::Projects => Self::Projects {},
            Place::Work => Self::Work {
                project: project()?,
            },
            Place::Running => Self::Running {},
            Place::Activity => Self::Activity {},
            Place::Agents => Self::Prompts {},
            Place::Agent => Self::agent(id?),
            Place::Schedules => Self::Schedules {},
            Place::Graphs => Self::Graphs {},
            Place::Extensions => Self::Extensions {},
            Place::Memory => Self::Memory {
                project: project()?,
            },
            Place::Documents => Self::Documents {},
            Place::Models => Self::Models {},
            Place::Downloads => Self::Downloads {},
            Place::General => Self::Settings {},
            Place::Appearance => Self::Appearance {},
            Place::Connections => Self::Providers {},
            Place::Messengers => Self::Messengers {},
            Place::Joshua => Self::Joshua {},
            Place::Tools => Self::Tools {},
            Place::Security => Self::Security {},
            Place::Gateway => Self::Gateway {},
            Place::Import => Self::Imports {},
        })
    }
    /// The place this route shows; `None` for routes that are not places.
    /// Its exhaustive match makes a new route choose a place (or none) before
    /// the tests build, so agents can name every page.
    pub(crate) fn place(&self) -> Option<Place> {
        Some(match self {
            Self::Workspace {} => Place::Home,
            Self::Conversations {} => Place::Conversations,
            Self::Chat { .. } => Place::Conversation,
            Self::Inbox {} => Place::Waiting,
            Self::Projects {} => Place::Projects,
            Self::Work { .. } => Place::Work,
            Self::Running {} => Place::Running,
            Self::Activity {} => Place::Activity,
            Self::Prompts {} => Place::Agents,
            Self::Agent { .. } => Place::Agent,
            Self::Schedules {} => Place::Schedules,
            Self::Graphs {} => Place::Graphs,
            Self::Extensions {} => Place::Extensions,
            Self::Memory { .. } => Place::Memory,
            Self::Documents {} => Place::Documents,
            Self::Models {} => Place::Models,
            Self::Downloads {} => Place::Downloads,
            Self::Settings {} => Place::General,
            Self::Appearance {} => Place::Appearance,
            Self::Providers {} => Place::Connections,
            Self::Messengers {} => Place::Messengers,
            Self::Joshua {} => Place::Joshua,
            Self::Tools {} => Place::Tools,
            Self::Security {} => Place::Security,
            Self::Gateway {} => Place::Gateway,
            Self::Imports {} => Place::Import,
            // First-run setup and unknown addresses are not places.
            Self::Welcome {} | Self::NotFound { .. } => return None,
        })
    }
    /// The place this route shows, with the conversation, agent or project
    /// it names, as an agent's request names them.
    pub(crate) fn place_and_id(&self) -> Option<(Place, Option<String>)> {
        let id = match self {
            Self::Chat { id, .. } => Some(id.to_string()),
            Self::Agent { id, .. } => Some(id.clone()),
            Self::Work { project } | Self::Memory { project } => project.map(|p| p.to_string()),
            _ => None,
        };
        Some((self.place()?, id))
    }
}
impl Route {
    pub(crate) fn is_current(&self, current: &Self) -> bool {
        match (self, current) {
            (Self::Memory { .. }, Self::Memory { .. }) => true,
            (Self::Work { .. }, Self::Work { .. }) => true,
            _ => self == current,
        }
    }

    pub(crate) fn icon(&self) -> IconName {
        match self {
            Self::Workspace {} | Self::NotFound { .. } => IconName::Home,
            Self::Chat { .. } | Self::Conversations {} => IconName::Sparkles,
            Self::Projects {} => IconName::Folder,
            Self::Work { .. } => IconName::Check,
            Self::Activity {} => IconName::Clock,
            Self::Running {} => IconName::Play,
            Self::Inbox {} => IconName::Bell,
            Self::Providers {} => IconName::Link,
            Self::Messengers {} => IconName::Send,
            Self::Models {} => IconName::Globe,
            Self::Downloads {} => IconName::Download,
            Self::Extensions {} => IconName::Code,
            Self::Documents {} => IconName::File,
            Self::Memory { .. } => IconName::Bookmark,
            Self::Schedules {} => IconName::Calendar,
            Self::Graphs {} => IconName::GitBranch,
            Self::Settings {} | Self::Appearance {} => IconName::Settings,
            Self::Prompts {} | Self::Agent { .. } => IconName::User,
            Self::Security {} => IconName::Lock,
            Self::Imports {} => IconName::Download,
            Self::Joshua {} => IconName::Terminal,
            Self::Tools {} => IconName::GitBranch,
            Self::Gateway {} => IconName::Globe,
            Self::Welcome {} => IconName::Check,
        }
    }
    /// The sidebar's pages in their groups, following the spec's model:
    /// what needs the user first, then the work, who does it, and what they
    /// use. Settings is in the sidebar's footer, with the gateway's status,
    /// which opens the Gateway page of the Settings area.
    pub(crate) fn navigation() -> Vec<NavSection> {
        let section = |heading, items| NavSection { heading, items };
        vec![
            section(
                None,
                vec![Self::Workspace {}, Self::Conversations {}, Self::Inbox {}],
            ),
            section(
                Some("Work"),
                vec![
                    Self::Projects {},
                    Self::Work { project: None },
                    Self::Running {},
                    Self::Activity {},
                ],
            ),
            section(
                Some("Agents"),
                vec![Self::Prompts {}, Self::Schedules {}, Self::Graphs {}],
            ),
            section(
                Some("Library"),
                vec![
                    Self::Extensions {},
                    Self::Memory { project: None },
                    Self::Documents {},
                    Self::Downloads {},
                ],
            ),
        ]
    }
    /// How a sidebar link to this page relates to the page being `shown`:
    /// the page itself, or the area it is part of.
    pub(crate) fn current_for(&self, shown: &Self) -> NavCurrent {
        match (self, shown) {
            (Self::Conversations {}, Self::Chat { .. }) => NavCurrent::Section,
            (Self::Prompts {}, Self::Agent { .. }) => NavCurrent::Section,
            _ if self.is_current(shown) => NavCurrent::Page,
            _ => NavCurrent::No,
        }
    }
    /// Every workspace page listed in navigation. Modal dialogs (Settings,
    /// Appearance, Get started, Import) are excluded.
    pub(crate) fn pages() -> impl Iterator<Item = Self> {
        Self::navigation()
            .into_iter()
            .flat_map(|section| section.items)
    }
    /// Whether this page is shown beside a list of its own: the conversations
    /// of the Chat area.
    pub(crate) fn brings_a_list(&self) -> bool {
        matches!(self, Self::Conversations {} | Self::Chat { .. })
    }
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Workspace {} => "Home",
            Self::Chat { .. } => "Conversation",
            Self::Conversations {} => "Chat",
            Self::Projects {} => "Projects",
            Self::Work { .. } => "Work board",
            Self::Activity {} => "Activity",
            Self::Running {} => "Running",
            Self::Inbox {} => "Inbox",
            Self::Providers {} => "Connections",
            Self::Messengers {} => "Messengers",
            Self::Models {} => "Models",
            Self::Downloads {} => "Downloads",
            Self::Extensions {} => "Extensions",
            Self::Documents {} => "Files & git",
            Self::Memory { .. } => "Memory",
            Self::Schedules {} => "Schedules",
            Self::Graphs {} => "Graphs",
            Self::Settings {} => "Settings",
            Self::Appearance {} => "Appearance",
            Self::Prompts {} => "Agents",
            Self::Agent { .. } => "Agent",
            Self::Security {} => "Security",
            Self::Imports {} => "Import",
            Self::Joshua {} => "Joshua",
            Self::Tools {} => "Commands & git",
            Self::Gateway {} => "Gateway",
            Self::Welcome {} => "Get started",
            Self::NotFound { .. } => "Page not found",
        }
    }
}

/// A group of sidebar pages; the first group has no heading.
pub(crate) struct NavSection {
    pub(crate) heading: Option<&'static str>,
    pub(crate) items: Vec<Route>,
}

/// Conversations open beside the first, in order. In an address they are
/// comma-separated ids, so a link naming one `split` conversation still opens.
/// The router requires a default; an empty list shows nothing beside.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Columns(Vec<Uuid>);

impl Columns {
    /// Most conversations a view shows side by side, the first included.
    pub(crate) const MAX_VISIBLE: usize = 4;

    /// The columns `ids` name, or none for an empty list.
    pub(crate) fn of(ids: impl IntoIterator<Item = Uuid>) -> Option<Self> {
        let ids: Vec<_> = ids.into_iter().collect();
        (!ids.is_empty()).then_some(Self(ids))
    }
    /// The conversations to show beside `first`: each once, never `first`
    /// itself, and no more than fit.
    pub(crate) fn beside(&self, first: Uuid) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = vec![];
        for id in &self.0 {
            if *id != first && !ids.contains(id) {
                ids.push(*id);
            }
        }
        ids.truncate(Self::MAX_VISIBLE - 1);
        ids
    }
}

impl std::fmt::Display for Columns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (n, id) in self.0.iter().enumerate() {
            if n > 0 {
                f.write_str(",")?;
            }
            write!(f, "{id}")?;
        }
        Ok(())
    }
}

impl std::str::FromStr for Columns {
    type Err = uuid::Error;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.split(',')
            .map(Uuid::parse_str)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[component]
fn Settings() -> Element {
    rsx! { OpenSettings { section: SettingsSection::General } }
}
#[component]
fn Gateway() -> Element {
    rsx! { OpenSettings { section: SettingsSection::Gateway } }
}
#[component]
fn Providers() -> Element {
    rsx! { OpenSettings { section: SettingsSection::Connections } }
}
#[component]
fn Messengers() -> Element {
    rsx! { OpenSettings { section: SettingsSection::Messengers } }
}
#[component]
fn Joshua() -> Element {
    rsx! { OpenSettings { section: SettingsSection::Joshua } }
}
#[component]
fn Tools() -> Element {
    rsx! { OpenSettings { section: SettingsSection::Tools } }
}
#[component]
fn Security() -> Element {
    rsx! { OpenSettings { section: SettingsSection::Security } }
}

#[component]
fn NotFound(segments: Vec<String>) -> Element {
    rsx! {
        PageFrame { icon: IconName::Help, title: "Page not found", description: "This address does not point to an Agent 206 page.",
            LinkButton { href: Route::Workspace {}.to_string(), variant: ButtonVariant::Primary, "Return to Home" }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dioxus::history::{History, MemoryHistory};
    use std::rc::Rc;

    /// The pane that lists the Settings area's pages beside the one open.
    const SETTINGS_PANE: &str = "aria-label=\"Settings pages\"";

    #[test]
    fn chat_composer_settings_buttons_open_dialogs_without_leaving_chat_or_losing_draft() {
        let thread = a206_core::Thread::new("Draft preserved".to_string(), a206_core::Mode::Chat);
        let id = thread.id;
        let mut snapshot = set_up();
        snapshot.threads = vec![thread];
        let mut app = Live::app(&format!("/conversations/{id}"), snapshot);
        app.type_into("a206-compose-input", "Keep this unsent draft");
        let drafts =
            crate::state::provided::<crate::conversation::Drafts>(&app.dom).expect("shell drafts");
        assert_eq!(
            app.dom
                .in_scope(ScopeId::ROOT, || drafts.of(id).text.peek().clone()),
            "Keep this unsent draft"
        );

        app.click_named("Connection settings");
        let conn = app.html();
        assert!(
            conn.contains("Settings</h2>") && conn.contains("Model providers"),
            "{conn}"
        );
        assert!(
            conn.contains(">Draft preserved</h1>"),
            "must stay on chat: {conn}"
        );
        app.click_named("Close settings");
        assert_eq!(
            app.dom
                .in_scope(ScopeId::ROOT, || drafts.of(id).text.peek().clone()),
            "Keep this unsent draft",
            "draft must survive Connections dialog"
        );

        app.click_named("Edit mode prompts");
        let prompts = app.html();
        assert!(
            prompts.contains("Mode prompts</h2>") && prompts.contains("Save prompt"),
            "{prompts}"
        );
        assert!(
            prompts.contains(">Draft preserved</h1>"),
            "must stay on chat: {prompts}"
        );
        app.click_named("Close mode prompts");
        assert_eq!(
            app.dom
                .in_scope(ScopeId::ROOT, || drafts.of(id).text.peek().clone()),
            "Keep this unsent draft",
            "draft must survive Mode prompts dialog"
        );

        app.click_named("Conversation details");
        assert!(app.html().contains("Open every section"));
        app.click("fc-btn--ghost !fc-btn--sm");
        app.click_id("inspector-manage-connections");
        let from_details = app.html();
        assert!(
            from_details.contains("Settings</h2>") && from_details.contains("Model providers"),
            "Manage connections must open Connections dialog: {from_details}"
        );
        assert!(
            !from_details.contains("Open every section"),
            "Manage connections must close Conversation details: {from_details}"
        );
        app.click_named("Close settings");
        assert_eq!(
            app.dom
                .in_scope(ScopeId::ROOT, || drafts.of(id).text.peek().clone()),
            "Keep this unsent draft",
            "draft must survive Manage connections from details"
        );
    }

    #[test]
    fn sidebar_gateway_button_opens_settings_gateway_dialog_without_navigating() {
        let mut app = Live::app("/projects", set_up());
        app.click_id("sidebar-gateway-status");
        let html = app.html();
        assert!(
            html.contains(">Projects</h1>"),
            "must stay on Projects: {html}"
        );
        assert!(
            html.contains("Settings</h2>") && html.contains("Connection details"),
            "Gateway button must open Settings dialog on Gateway tab: {html}"
        );
    }

    #[test]
    fn legacy_settings_urls_open_settings_dialog_over_workspace() {
        for (path, expected) in [
            ("/connections", "Model providers"),
            ("/settings/security", "Encrypted vault"),
            ("/gateway", "Connection details"),
        ] {
            let mut app = Live::app(path, set_up());
            app.settle();
            let html = app.html();
            assert!(
                html.contains(">Home</h1>"),
                "{path} should render over Home: {html}"
            );
            assert!(
                html.contains("Settings</h2>") && html.contains(expected),
                "{path} should open Settings dialog with {expected}: {html}"
            );
        }
    }

    /// APP-001: every place agents name opens its route, and that route
    /// shows the same place under the same heading.
    #[test]
    fn every_place_opens_its_route() {
        let conversation = Uuid::new_v4().to_string();
        let project = Uuid::new_v4().to_string();
        for place in Place::ALL {
            let id = match place.takes() {
                a206_core::app::Takes::Nothing => None,
                a206_core::app::Takes::Conversation => Some(conversation.as_str()),
                a206_core::app::Takes::Agent => Some("coder"),
                a206_core::app::Takes::Project => Some(project.as_str()),
            };
            let route = Route::of_place(place, id).expect("place opens");
            assert_eq!(route.place(), Some(place), "{route}");
            assert_eq!(route.label(), place.label(), "{place:?}");
        }
        assert_eq!(Route::of_place(Place::Conversation, None), None);
        assert_eq!(Route::of_place(Place::Conversation, Some("x")), None);
        assert_eq!(
            Route::of_place(Place::Work, None),
            Some(Route::Work { project: None })
        );
    }

    #[test]
    fn sidebar_navigation_uses_unique_icons() {
        let mut seen = std::collections::HashSet::new();
        for section in Route::navigation() {
            for route in section.items {
                assert!(
                    seen.insert(route.icon()),
                    "duplicate sidebar icon {:?} for {route:?}",
                    route.icon()
                );
            }
        }
        assert!(
            !seen.contains(&IconName::Settings),
            "sidebar workspace links must not reuse Settings icon"
        );
    }

    #[test]
    fn pages_list_only_workspace_pages_not_modal_settings() {
        let pages: Vec<Route> = Route::pages().collect();
        let nav: Vec<Route> = Route::navigation()
            .into_iter()
            .flat_map(|section| section.items)
            .collect();
        assert_eq!(pages, nav);
        for modal in [
            Route::Settings {},
            Route::Providers {},
            Route::Messengers {},
            Route::Joshua {},
            Route::Tools {},
            Route::Security {},
            Route::Gateway {},
            Route::Appearance {},
            Route::Welcome {},
            Route::Imports {},
        ] {
            assert!(
                !pages.contains(&modal),
                "{modal} is a dialog and must not be in Route::pages(): {pages:?}"
            );
            assert!(!modal.brings_a_list(), "{modal} must not bring a list");
        }
        assert!(Route::Conversations {}.brings_a_list());
    }

    #[test]
    fn conversation_addresses_round_trip_and_reject_malformed_identity() {
        let id = Uuid::new_v4();
        let split = Uuid::new_v4();
        for route in [
            Route::Chat {
                gateway: None,
                id,
                split: None,
                message: None,
            },
            Route::Chat {
                gateway: None,
                id,
                split: Columns::of([split]),
                message: None,
            },
            Route::Chat {
                gateway: None,
                id,
                split: None,
                message: Some(split),
            },
            Route::Chat {
                gateway: None,
                id,
                split: Columns::of([split]),
                message: Some(id),
            },
            Route::Chat {
                gateway: None,
                id,
                split: Columns::of([split, Uuid::new_v4(), Uuid::new_v4()]),
                message: None,
            },
        ] {
            assert_eq!(route.to_string().parse::<Route>().unwrap(), route);
        }

        assert_eq!(
            format!("/conversations/{id}").parse::<Route>().unwrap(),
            Route::Chat {
                gateway: None,
                id,
                split: None,
                message: None
            }
        );
        for path in ["/conversations/not-a-uuid", "/unknown/page"] {
            assert!(matches!(
                path.parse::<Route>().unwrap(),
                Route::NotFound { .. }
            ));
        }
    }

    #[test]
    fn project_memory_address_keeps_its_optional_project() {
        let project = Uuid::new_v4();
        assert!(
            Route::navigation()
                .into_iter()
                .flat_map(|section| section.items)
                .any(|route| route == Route::Memory { project: None })
        );
        let routes = [
            Route::Memory { project: None },
            Route::Memory {
                project: Some(project),
            },
        ];
        for route in &routes {
            assert_eq!(route.to_string().parse::<Route>().unwrap(), route.clone());
        }
        assert!(routes[0].is_current(&routes[1]));
    }

    #[test]
    fn project_memory_deep_link_renders_the_shared_page() {
        let project = Uuid::new_v4();
        let (dom, history) = app_at(&format!("/memory?project={project}"));
        let html = dioxus_ssr::render(&dom);
        assert_eq!(
            history.current_route(),
            format!("/memory?project={project}")
        );
        assert!(html.contains(">Memory</h1>"));
        assert!(html.contains("never added to a conversation automatically"));
    }

    #[test]
    fn project_work_deep_link_renders_the_board() {
        let project = Uuid::new_v4();
        let path = format!("/work?project={project}");
        let (dom, history) = app_at(&path);
        let html = dioxus_ssr::render(&dom);
        assert_eq!(history.current_route(), path);
        assert!(html.contains(">Work board</h1>"));
        assert!(html.contains("Create a project to organize work"));
    }

    /// Complete first-time setup once for this test process; the client stays lazy,
    /// so rendering never launches a gateway.
    pub(crate) fn configured() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let root = std::env::temp_dir().join(format!("a206-ui-{}", Uuid::new_v4()));
            a206_runtime::connection::save(
                &root,
                &a206_core::GatewayConnection::new(a206_core::GatewayTarget::Local),
            )
            .unwrap();
            crate::configure(root, None, None);
        });
    }

    fn app_at(path: &str) -> (VirtualDom, Rc<dyn History>) {
        configured();
        let history: Rc<dyn History> = Rc::new(MemoryHistory::with_initial_path(path));
        let mut dom = VirtualDom::new(crate::App);
        dom.provide_root_context(history.clone());
        dom.rebuild_in_place();
        (dom, history)
    }

    /// The app at `path`, with `snapshot` as if the gateway had sent it.
    fn app_with(path: &str, snapshot: a206_core::Snapshot) -> VirtualDom {
        configured();
        let mut dom = VirtualDom::new(crate::App);
        dom.provide_root_context(
            Rc::new(MemoryHistory::with_initial_path(path)) as Rc<dyn History>
        );
        dom.provide_root_context(crate::Preloaded(snapshot));
        dom.rebuild_in_place();
        dom
    }

    /// What the app at `path` shows of `snapshot`.
    fn app_showing(path: &str, snapshot: a206_core::Snapshot) -> String {
        dioxus_ssr::render(&app_with(path, snapshot))
    }

    #[test]
    fn details_open_when_asked_for_and_a_closed_section_holds_nothing() {
        let thread = a206_core::Thread::new("Details".to_string(), a206_core::Mode::Chat);
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread.clone()];
        let mut dom = app_with(&format!("/conversations/{}", thread.id), snapshot);
        // The dialog's own button; the title bar's only names the details.
        let pane = "Open every section";
        assert!(!dioxus_ssr::render(&dom).contains(pane));

        let crate::conversation::Details {
            mut open,
            mut expanded,
        } = crate::state::provided(&dom).expect("the shell provides the state of the details");
        let mut shown = |change: &mut dyn FnMut()| {
            dom.in_scope(dioxus::core::ScopeId::ROOT, change);
            dom.render_immediate(&mut dioxus::core::NoOpMutations);
            dioxus_ssr::render(&dom)
        };
        // What each section other than the first holds once it is open.
        let inside = [
            "Compact earlier messages",
            "Manage connections",
            "Save limits",
            "Subagent models",
        ];
        let html = shown(&mut || open.set(Some(thread.id)));
        assert!(html.contains(pane), "{html}");
        // Usage starts open. Every other section is named and holds nothing.
        assert!(html.contains("Nothing reported yet"), "{html}");
        for title in ["Context", "Engine and grants", "Run limits", "Delegation"] {
            assert!(html.contains(title), "{title} is missing: {html}");
        }
        for text in inside {
            assert!(
                !html.contains(text),
                "a closed section holds {text}: {html}"
            );
        }
        let html = shown(&mut || expanded.set(true));
        for text in inside {
            assert!(html.contains(text), "no open section holds {text}: {html}");
        }
        let html = shown(&mut || open.set(None));
        assert!(!html.contains(pane), "{html}");
    }

    /// A conversation as the shell shows it: with drafts and no details
    /// open.
    #[component]
    fn Conversing(id: Uuid) -> Element {
        use_context_provider(crate::conversation::Drafts::new);
        let details = crate::conversation::Details::use_new();
        use_context_provider(|| details);
        rsx! { Chat { id, split: None::<Columns>, message: None::<Uuid> } }
    }

    #[test]
    fn opening_and_closing_details_keeps_an_answer_being_typed() {
        let mut thread = a206_core::Thread::new("Asked".to_string(), a206_core::Mode::Chat);
        thread.prompts = vec![a206_core::UserPrompt {
            id: Uuid::new_v4(),
            call: "call".to_string(),
            question: "Which branch should this go to?".to_string(),
            choices: Vec::new(),
            other: true,
            requested_at: 1,
        }];
        let id = thread.id;
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread];
        let mut page = Live::page(snapshot, move || rsx! { Conversing { id } });
        // The dialog's own button; the title bar's only names the details.
        let pane = "Open every section";
        page.type_into(
            "fc-input--autosize !a206-compose-input",
            "The release branch",
        );
        page.written();

        page.click_named("Conversation details");
        assert!(page.html().contains(pane), "the details opened");
        page.click_named("Close details");
        assert!(!page.html().contains(pane), "the details closed");
        // Closed, the dialog is still there, so it is the platform that
        // closes it and focus goes back to the control that opened it.
        assert!(
            page.html().contains("Conversation details</h2>"),
            "the dialog left the page instead of closing"
        );
        // The composer's usage figures open the same dialog.
        page.click("a206-context-widget");
        assert!(page.html().contains(pane), "the details opened again");
        page.click_named("Close details");
        assert!(!page.html().contains(pane));
        // The conversation was there throughout: none of it was written again.
        let written = page.written();
        assert!(
            !written.iter().any(|text| text.contains("Which branch")),
            "the conversation was built again: {written:?}"
        );

        // The answer is still in its field, so it is what gets sent. An empty
        // field would be refused here, before anything is sent.
        page.click("fc-btn--primary !fc-btn--icon !fc-btn--sm");
        let html = page.html();
        assert!(!html.contains("an answer cannot be empty"), "{html}");
        assert!(
            html.contains("snapshot stands in for the gateway"),
            "{html}"
        );
    }

    #[test]
    fn a_refused_command_in_the_details_says_why_inside_them() {
        let mut thread = a206_core::Thread::new("Short".to_string(), a206_core::Mode::Chat);
        thread.model = Some(a206_core::ModelKey {
            provider: Uuid::new_v4(),
            model: "model".to_string(),
        });
        let id = thread.id;
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread];
        let mut page = Live::page(snapshot, move || rsx! { Conversing { id } });
        page.click_named("Conversation details");
        page.click("fc-btn--ghost !fc-btn--sm");
        // Compact earlier messages, which the stand-in gateway refuses. The
        // section also offers the mode's defaults, so the button is found by
        // what it says it does.
        let compact = page.found(|attributes| {
            attributes
                .get("title")
                .is_some_and(|title| title.starts_with("Summarize"))
        });
        page.click_on(page.one("compact", compact));
        let html = page.html();
        let dialog = html.split("<dialog").nth(1).expect("the details are open");
        assert!(
            dialog.contains("snapshot stands in for the gateway"),
            "the refusal is not in the dialog: {dialog}"
        );
    }

    #[test]
    fn details_left_by_a_link_stay_closed_when_their_conversation_opens_again() {
        let thread = a206_core::Thread::new("Linked".to_string(), a206_core::Mode::Chat);
        let id = thread.id;
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread];
        let mut app = Live::app(&format!("/conversations/{id}"), snapshot);
        let open = "Open every section";
        app.click_named("Conversation details");
        assert!(app.html().contains(open));
        // As Manage connections in the dialog does.
        app.go(Route::Providers {});
        app.go(Route::Chat {
            gateway: None,
            id,
            split: None,
            message: None,
        });
        assert!(!app.html().contains(open), "the details opened unasked");
    }

    #[test]
    fn opening_every_section_builds_none_of_them_again() {
        let thread = a206_core::Thread::new("Limits".to_string(), a206_core::Mode::Chat);
        let id = thread.id;
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread];
        let mut page = Live::page(snapshot, move || rsx! { Conversing { id } });
        page.click_named("Conversation details");
        page.written();
        // What the run limits editor writes when it is built.
        let limits = |written: &[String]| written.iter().any(|text| text.contains("Saved here:"));

        // The dialog's one plain button opens every section, then closes them.
        let every_section = "fc-btn--ghost !fc-btn--sm";
        page.click(every_section);
        assert!(page.html().contains("Save limits"));
        assert!(limits(&page.written()), "opening a section builds it");
        // Closed and opened again, in bulk, each section is the one it was:
        // a limit being edited is still in its field.
        assert!(page.html().contains("Close every section"));
        page.click(every_section);
        assert!(page.html().contains("Save limits"), "a built section stays");
        page.click(every_section);
        let written = page.written();
        assert!(
            !limits(&written),
            "run limits were built again: {written:?}"
        );
    }

    /// Whether the main menu is wide, from its toggle: `false` is the rail.
    fn menu_is_wide(html: &str) -> bool {
        let toggle = "aria-label=\"Navigation sidebar\" aria-expanded=\"";
        let state = html.split(toggle).nth(1).expect("the menu has a toggle");
        state.starts_with("true")
    }

    #[test]
    fn the_main_menu_is_its_rail_beside_a_list_and_each_width_is_remembered() {
        let thread = a206_core::Thread::new("Listed".to_string(), a206_core::Mode::Chat);
        let chat = format!("/conversations/{}", thread.id);
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread];
        // Chat brings a conversation list of its own, which is then the only
        // wide column on the left.
        for (path, wide) in [
            ("/", true),
            ("/projects", true),
            ("/agents", true),
            ("/conversations", false),
            (chat.as_str(), false),
        ] {
            let html = app_showing(path, snapshot.clone());
            assert_eq!(menu_is_wide(&html), wide, "{path}");
        }

        // The toggle changes the width for the kind of area on screen.
        let mut app = Live::app("/", snapshot);
        app.click_named("Navigation sidebar");
        assert!(!menu_is_wide(&app.html()), "Home's menu folds");
        app.go(Route::Conversations {});
        assert!(!menu_is_wide(&app.html()));
        app.click_named("Navigation sidebar");
        assert!(menu_is_wide(&app.html()), "the menu opens beside the list");
        // Opening Settings keeps the active Chat page and its sidebar width.
        app.go(Route::Settings {});
        assert!(
            menu_is_wide(&app.html()),
            "Settings overlay keeps Chat's menu width"
        );
        app.go(Route::Workspace {});
        assert!(!menu_is_wide(&app.html()), "Home's menu is as it was left");
        app.go(Route::Conversations {});
        assert!(menu_is_wide(&app.html()), "and so is the one beside a list");
    }

    #[test]
    fn the_main_menu_shows_the_gateways_state_in_color() {
        let sidebar = |html: &str| {
            html.split("aria-label=\"Workspace navigation\"")
                .nth(1)
                .unwrap()
                .split("</nav>")
                .next()
                .unwrap()
                .to_owned()
        };
        // A snapshot means the gateway answered, and GatewayStatus sits inside
        // NavFooter so desktop retains bottom-pinning and its divider border.
        let connected = sidebar(&app_showing("/", crate::empty_snapshot()));
        assert!(connected.contains("fc-badge--success"), "{connected}");
        assert!(connected.contains("Gateway connected"), "{connected}");
        let footer = connected
            .split("class=\"fc-nav__footer\"")
            .nth(1)
            .and_then(|rest| rest.split("</ul></div>").next())
            .expect("sidebar must render NavFooter");
        assert!(
            footer.contains("sidebar-gateway-status"),
            "GatewayStatus must sit inside NavFooter: {footer}"
        );
        let (dom, _) = app_at("/");
        let offline = sidebar(&dioxus_ssr::render(&dom));
        assert!(offline.contains("fc-badge--warning"), "{offline}");
        assert!(offline.contains("Gateway offline"), "{offline}");
        // The rail has no room for the words: the dot keeps its color, and
        // the control keeps its accessible name.
        let rail = sidebar(&app_showing("/conversations", crate::empty_snapshot()));
        assert!(rail.contains("fc-badge--success"), "{rail}");
        assert!(rail.contains("aria-label=\"Gateway connected\""), "{rail}");
        assert!(!rail.contains(">Gateway connected<"), "{rail}");
    }

    #[test]
    fn new_chat_and_search_are_above_the_conversation_list() {
        let html = app_showing("/conversations", crate::empty_snapshot());
        let menu = html
            .split("aria-label=\"Workspace navigation\"")
            .nth(1)
            .unwrap()
            .split("</nav>")
            .next()
            .unwrap();
        assert!(
            !menu.contains("New chat") && !menu.contains("Search"),
            "{menu}"
        );
        let list = html
            .split(">Conversations</h2>")
            .nth(1)
            .unwrap()
            .split("</aside>")
            .next()
            .unwrap();
        assert!(list.contains("New chat"), "{list}");
        assert!(list.contains("Search"), "{list}");

        // Search opens the palette, as Ctrl+K does anywhere.
        let palette_open = |html: &str| {
            html.split("<dialog")
                .filter_map(|dialog| dialog.split('>').next())
                .any(|tag| tag.contains("a206-palette") && tag.contains("open=true"))
        };
        let mut app = Live::app("/conversations", crate::empty_snapshot());
        assert!(!palette_open(&app.html()));
        app.click("fc-btn--secondary fc-btn--sm !fc-btn--icon");
        assert!(palette_open(&app.html()), "{}", app.html());
    }

    #[test]
    fn every_view_has_one_title_bar_and_the_sidebar_lists_no_conversations() {
        let threads: Vec<_> = (0..30)
            .map(|_| a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat))
            .collect();
        let open = threads[7].clone();
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = threads.clone();
        let chat = format!("/conversations/{}", open.id);
        let split = format!("{chat}?split={}", threads[3].id);
        for path in [
            "/",
            "/conversations",
            &chat,
            &split,
            "/projects",
            "/agents",
            "/extensions",
        ] {
            let html = app_showing(path, snapshot.clone());
            assert_eq!(
                html.matches("<header class=\"fc-page__header").count(),
                1,
                "{path}"
            );
            assert_eq!(html.matches("<h1").count(), 1, "{path}");
            // However many conversations there are, the sidebar stays the
            // same list of areas.
            let sidebar = html
                .split("aria-label=\"Workspace navigation\"")
                .nth(1)
                .unwrap()
                .split("</nav>")
                .next()
                .unwrap();
            assert!(!sidebar.contains("href=\"/conversations/"), "{path}");
            // Nav links + Settings button + Gateway status in NavFooter.
            let expected_items = Route::pages().count() + 2;
            assert_eq!(
                sidebar.matches("<li").count(),
                expected_items,
                "{path}: {sidebar}"
            );
        }
        // The Chat area lists them instead, beside the open conversation,
        // whose title is the bar's.
        let html = app_showing(&chat, snapshot);
        let list = html
            .split(">Conversations</h2>")
            .nth(1)
            .unwrap()
            .split("</aside>")
            .next()
            .unwrap();
        for thread in &threads {
            assert!(
                list.contains(&thread.title),
                "{} is not listed",
                thread.title
            );
        }
        assert!(html.contains(&format!(">{}</h1>", open.title)), "{html}");
    }

    /// The Agents page was "Agent modes" at `/settings/modes`. A link saved
    /// then still opens it, at the address it has now.
    #[test]
    fn the_old_agent_modes_address_opens_the_agents_page() {
        for path in ["/agents", "/settings/modes"] {
            let (dom, history) = app_at(path);
            let html = dioxus_ssr::render(&dom);
            assert_eq!(history.current_route(), "/agents", "{path}");
            assert!(html.contains(">Agents</h1>"), "{path}: {html}");
            assert!(!html.contains("Page not found"), "{path}");
        }
    }

    #[test]
    fn import_opens_its_steps_in_a_dialog_over_home() {
        let mut app = Live::app("/settings/import", crate::empty_snapshot());
        app.settle();
        let html = app.html();
        assert!(html.contains(">Home</h1>"), "{html}");
        assert!(html.contains("aria-label=\"Import steps\""), "{html}");
        assert!(html.contains("Choose what to add"), "{html}");
        assert!(html.contains("Preview import"), "{html}");
        assert!(html.contains("Settings directory"), "{html}");
        assert!(html.contains("Import source tool"), "{html}");
        assert!(html.contains("What import leaves out"), "{html}");
    }

    /// A snapshot with a model provider, so setup does not open by itself.
    fn set_up() -> a206_core::Snapshot {
        let mut snapshot = crate::empty_snapshot();
        snapshot.settings.providers.push(a206_core::ProviderConfig {
            id: Uuid::new_v4(),
            label: "Local".into(),
            base_url: "http://127.0.0.1:11434".into(),
            credential: None,
            api: Default::default(),
            shared: false,
        });
        snapshot
    }

    #[test]
    fn joshua_adds_an_instance_from_a_dialog() {
        let mut app = Live::page(set_up(), || rsx! { crate::joshua::Joshua {} });
        let html = app.html();
        assert!(html.contains(">Joshua</h1>"), "{html}");
        assert!(html.contains("Add local Joshua"), "{html}");
        assert!(!html.contains("Models directory"), "{html}");
        app.click("fc-btn fc-btn--primary");
        app.settle();
        let html = app.html();
        assert!(html.contains(">Add Joshua instance</h2>"), "{html}");
        for field in [
            "Instance name",
            "Host",
            "Local API port",
            "Models directory",
        ] {
            assert!(html.contains(field), "{field}: {html}");
        }
        assert!(html.contains("Save and start"), "{html}");
        assert!(
            html.contains("Start engine immediately after saving"),
            "{html}"
        );
    }

    #[test]
    fn pages_list_what_exists_and_add_in_a_dialog() {
        for (page, opener, title, fields) in [
            (
                Route::Projects {},
                "New project",
                ">New project</h2>",
                &["Project name", "Project folder"][..],
            ),
            (
                Route::Downloads {},
                "New download",
                ">New download</h2>",
                &["Download URL", "Filename", "Expected SHA-256"][..],
            ),
            (
                Route::Messengers {},
                "Add messenger",
                ">Add a messenger</h2>",
                &["Vault credential"][..],
            ),
            (
                Route::Schedules {},
                "Add a trigger",
                ">Add a trigger</h2>",
                &["What makes the trigger fire", "How it repeats"][..],
            ),
        ] {
            let mut app = Live::app(&page.to_string(), set_up());
            app.settle();
            let html = app.html();
            assert!(html.contains(opener), "{html}");
            for field in fields {
                assert!(
                    !html.contains(field),
                    "{field} waits for the dialog: {html}"
                );
            }
            app.click("fc-btn fc-btn--primary fc-btn--sm");
            app.settle();
            let html = app.html();
            assert!(html.contains(title), "{html}");
            for field in fields {
                assert!(html.contains(field), "{field}: {html}");
            }
        }
    }

    #[test]
    fn pages_have_a_header_without_back_or_forward_buttons() {
        for path in ["/", "/projects", "/agents", "/extensions"] {
            let mut app = Live::app(path, set_up());
            app.settle();
            let html = app.html();
            assert_eq!(html.matches("<h1 ").count(), 1, "{path}: {html}");
            assert!(
                !html.contains("Go back") && !html.contains("Go forward"),
                "{path}: {html}"
            );
            assert!(!html.contains("fc-page__nav"), "{path}: {html}");
        }
    }

    #[test]
    fn shared_router_renders_initial_page_and_back_forward_history() {
        let (mut dom, history) = app_at("/agents");
        let initial = dioxus_ssr::render(&dom);
        assert!(initial.contains(">Agents</h1>"));
        assert!(!initial.contains(SETTINGS_PANE));
        let router = dom.in_scope(ScopeId::ROOT, || dioxus::router::root_router().unwrap());
        dom.in_scope(ScopeId::ROOT, || {
            router.push(Route::Projects {});
        });
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(history.current_route(), "/projects");
        assert!(dioxus_ssr::render(&dom).contains(">Projects</h1>"));
        dom.in_scope(ScopeId::ROOT, || router.go_back());
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(history.current_route(), "/agents");
        assert!(dioxus_ssr::render(&dom).contains(">Agents</h1>"));
        dom.in_scope(ScopeId::ROOT, || router.go_forward());
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(history.current_route(), "/projects");
        assert!(dioxus_ssr::render(&dom).contains(">Projects</h1>"));
        // Opening Settings or Appearance overlays preserves current route & history.
        dom.in_scope(ScopeId::ROOT, || {
            router.push(Route::Providers {});
        });
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        let settings_html = dioxus_ssr::render(&dom);
        assert!(
            settings_html.contains("Settings</h2>") && settings_html.contains("Model providers")
        );
        assert!(settings_html.contains(">Projects</h1>"));
        assert_eq!(history.current_route(), "/projects");
        dom.in_scope(ScopeId::ROOT, || {
            router.push(Route::Appearance {});
        });
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("<dialog") && html.contains("Close appearance"));
        assert!(!html.contains(">Appearance</h1>"));
        assert!(history.can_go_back());
        assert!(!history.can_go_forward());
    }

    #[test]
    fn settings_dialog_lists_all_sections_and_never_uses_settings_pane() {
        let mut app = Live::app("/settings", set_up());
        app.settle();
        let html = app.html();
        assert!(html.contains(">Home</h1>"), "{html}");
        assert!(!html.contains(SETTINGS_PANE), "{html}");
        assert!(html.contains("Settings</h2>"), "{html}");
        assert!(html.contains("aria-label=\"Settings sections\""), "{html}");
        for section in SettingsSection::ALL {
            assert!(
                html.replace("&amp;", "&")
                    .replace("&#38;", "&")
                    .contains(section.label()),
                "missing tab {}",
                section.label()
            );
        }
        // Appearance, Mode prompts & defaults, Get started and Import open as dialogs from General.
        assert!(!html.contains("href=\"/settings/appearance\""));
        assert!(html.contains("Change appearance"));
        assert!(html.contains("Edit mode defaults"));
        app.go(Route::Security {});
        let sec = app.html();
        assert!(sec.contains("Encrypted vault") && !sec.contains(SETTINGS_PANE));
        assert_eq!(sec.matches("<h1").count(), 1, "{sec}");
        app.go(Route::Gateway {});
        let gw = app.html();
        assert!(gw.contains("Connection details") && !gw.contains(SETTINGS_PANE));
        // Navigating to a workspace page closes the dialog.
        app.go(Route::Projects {});
        let proj = app.html();
        assert!(proj.contains(">Projects</h1>") && !proj.contains("Connection details"));
    }

    #[test]
    fn get_started_is_a_dialog_over_home_not_a_settings_page() {
        let mut app = Live::app("/welcome", crate::empty_snapshot());
        app.settle();
        let html = app.html();
        assert!(html.contains(">Home</h1>"), "{html}");
        assert!(html.contains("aria-label=\"Setup steps\""), "{html}");
        assert!(!html.contains("href=\"/welcome\""), "{html}");
        assert!(!html.contains("href=\"/settings/import\""), "{html}");
    }

    #[test]
    fn setup_opens_by_itself_once_until_a_provider_is_connected() {
        let setup_open = |html: &str| html.contains("aria-label=\"Setup steps\"");
        let mut fresh = Live::app("/", crate::empty_snapshot());
        fresh.settle();
        assert!(setup_open(&fresh.html()), "{}", fresh.html());
        let mut set_up = Live::app("/", set_up());
        set_up.settle();
        assert!(!setup_open(&set_up.html()), "{}", set_up.html());
    }

    #[test]
    fn setup_waits_for_the_gateway_and_stays_closed_once_dismissed() {
        let setup_open = |html: &str| html.contains("aria-label=\"Setup steps\"");
        let mut app = Live::app("/", set_up());
        app.settle();
        let state = crate::state::provided::<crate::State>(&app.dom).expect("the shell's state");
        let tasks =
            crate::state::provided::<crate::tasks::Tasks>(&app.dom).expect("the shell's tasks");
        let change = |app: &mut Live, change: &dyn Fn(crate::State, crate::tasks::Tasks)| {
            app.dom
                .in_scope(dioxus::core::ScopeId::ROOT, || change(state, tasks));
            app.settle();
            setup_open(&app.html())
        };
        // The gateway goes away and comes back without a provider: setup
        // waits until it is connected again, then opens by itself.
        let waiting = change(&mut app, &|mut state, _| {
            state.connected.set(false);
            state.data.write().settings.providers.clear();
        });
        assert!(!waiting, "setup opened before the gateway was back");
        assert!(change(&mut app, &|mut state, _| state.connected.set(true)));
        // Not now: it does not come back by itself while the app runs.
        assert!(!change(&mut app, &|_, tasks: crate::tasks::Tasks| tasks.close()));
        assert!(!change(&mut app, &|mut state, _| state
            .connected
            .set(false)));
        assert!(!change(&mut app, &|mut state, _| state.connected.set(true)));
    }

    #[test]
    fn a_pinned_conversation_leads_the_list_and_its_bar_offers_to_unpin_it() {
        let mut snapshot = crate::empty_snapshot();
        snapshot.settings.providers.push(a206_core::ProviderConfig {
            id: Uuid::new_v4(),
            label: "Local".into(),
            base_url: "http://127.0.0.1:11434".into(),
            credential: None,
            api: Default::default(),
            shared: false,
        });
        let pinned = a206_core::Thread::new("Pinned plan".into(), a206_core::Mode::Chat);
        let other = a206_core::Thread::new("Other chat".into(), a206_core::Mode::Chat);
        snapshot.settings.pinned_threads = vec![pinned.id];
        let (pinned_id, other_id) = (pinned.id, other.id);
        snapshot.threads = vec![pinned, other];
        let mut app = Live::app(&format!("/conversations/{pinned_id}"), snapshot.clone());
        app.settle();
        let html = app.html();
        assert!(
            html.contains("aria-label=\"Pinned conversations\""),
            "{html}"
        );
        assert!(html.find("Pinned plan") < html.find("Other chat"), "{html}");
        assert!(html.contains("aria-label=\"Unpin conversation\""), "{html}");
        let mut app = Live::app(&format!("/conversations/{other_id}"), snapshot);
        app.settle();
        assert!(app.html().contains("aria-label=\"Pin conversation\""));
    }

    #[test]
    fn deep_links_wait_for_gateway_and_unknown_routes_offer_recovery() {
        let (dom, _) = app_at(&format!("/conversations/{}", Uuid::new_v4()));
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Opening conversation"));
        assert!(!html.contains("Conversation unavailable"));
        let (dom, _) = app_at("/conversations/invalid");
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(">Page not found</h1>"));
        assert!(html.contains("Return to Home"));
    }

    #[test]
    fn manual_browser_is_absent_and_its_old_address_offers_recovery() {
        let (dom, _) = app_at("/");
        let html = dioxus_ssr::render(&dom);
        assert!(!html.contains("href=\"/browser\""));
        let (dom, history) = app_at("/browser");
        let html = dioxus_ssr::render(&dom);
        assert_eq!(history.current_route(), "/browser");
        assert!(matches!(
            "/browser".parse::<Route>().unwrap(),
            Route::NotFound { .. }
        ));
        assert!(html.contains(">Page not found</h1>") && html.contains("Return to Home"));
        assert!(!html.contains("<iframe") && !html.contains("Preview URL"));
    }

    #[derive(Clone)]
    struct ThreadFixture {
        snapshot: a206_core::Snapshot,
        id: Uuid,
        split: Option<Columns>,
        message: Option<Uuid>,
        /// The conversation whose details are open.
        details: Option<Uuid>,
    }

    #[derive(Clone, Debug, PartialEq, Routable)]
    enum FixtureRoute {
        #[route("/")]
        ThreadView {},
    }

    #[component]
    fn SetupView() -> Element {
        let state = crate::State {
            data: use_signal(crate::empty_snapshot),
            loaded: use_signal(|| false),
            connected: use_signal(|| false),
            gateway: use_signal(|| None),
            gateway_busy: use_signal(|| None),
            gateway_generation: use_signal(|| 0),
            status: use_signal(String::new),
            error: use_signal(|| None),
            outage: use_signal(|| None),
            theme: use_signal(|| ThemeChoice::from_design(Design::Helix)),
            appearance: use_signal(|| false),
            setup: use_signal(|| true),
            navigator: navigator(),
        };
        use_context_provider(|| state);
        rsx! { crate::setup::GatewaySetup {} }
    }
    #[derive(Clone, Debug, PartialEq, Routable)]
    enum SetupRoute {
        #[route("/settings/security")]
        SetupView {},
    }
    #[test]
    fn gateway_setup_offers_local_and_verified_ssh_targets() {
        configured();
        fn setup_app() -> Element {
            rsx! { Router::<SetupRoute> {} }
        }
        let mut dom = VirtualDom::new(setup_app);
        dom.provide_root_context(
            Rc::new(MemoryHistory::with_initial_path("/settings/security")) as Rc<dyn History>,
        );
        dom.rebuild_in_place();
        // Let the setup status resource resolve, then render what it shows.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(dom.wait_for_work());
        dom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(">Choose your gateway</h1>"));
        assert!(html.contains("This computer"));
        assert!(html.contains("A remote gateway over SSH"));
        assert!(html.contains("value=\"local\" checked"), "{html}");
        // Setup walks its steps one at a time: a local gateway only has to be chosen.
        assert!(
            html.contains("aria-label=\"Gateway setup steps\""),
            "{html}"
        );
        assert!(html.contains("Step 1 of 2: Where it runs"), "{html}");
        assert!(html.contains(">Next<"), "{html}");
        assert!(!html.contains("Use this computer"), "{html}");
        // A configured client may leave setup without changing its gateway.
        assert!(html.contains("Keep current gateway"));
        assert!(!html.contains(SETTINGS_PANE), "{html}");
    }

    /// What a [`render_page`] test renders.
    #[derive(Clone)]
    struct PageUnderTest(std::rc::Rc<dyn Fn() -> Element>);

    #[derive(Clone, Debug, PartialEq, Routable)]
    enum PageRoute {
        #[route("/")]
        TestPage {},
    }

    #[component]
    fn TestPage() -> Element {
        let state = loaded_state(use_context::<a206_core::Snapshot>());
        use_context_provider(|| state);
        (use_context::<PageUnderTest>().0)()
    }

    /// Render `page` once, under a router and loaded state showing `snapshot`.
    pub(crate) fn render_page(
        snapshot: a206_core::Snapshot,
        page: impl Fn() -> Element + 'static,
    ) -> String {
        use dioxus::history::{History, MemoryHistory};
        use std::rc::Rc;
        fn app() -> Element {
            rsx! { Router::<PageRoute> {} }
        }
        let mut dom = VirtualDom::new(app);
        dom.provide_root_context(snapshot);
        dom.provide_root_context(PageUnderTest(Rc::new(page)));
        dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    /// A page a test can click and type in, as a desktop host would: it keeps
    /// the attributes each element was given, finds an element by them, and
    /// sends it the event. A test's snapshot stands in for the gateway, so
    /// every command the page sends is refused at once.
    pub(crate) struct Live {
        dom: VirtualDom,
        /// The attributes of each element in the document.
        elements:
            std::collections::BTreeMap<usize, std::collections::BTreeMap<&'static str, String>>,
        /// The node each node is inside, so what leaves with a removed node
        /// is forgotten with it.
        inside: std::collections::BTreeMap<usize, usize>,
        /// The nodes the edits have made and not placed yet.
        stack: Vec<usize>,
        written: Vec<String>,
    }
    impl Live {
        /// `page` mounted under a router and loaded state showing `snapshot`.
        pub(crate) fn page(
            snapshot: a206_core::Snapshot,
            page: impl Fn() -> Element + 'static,
        ) -> Self {
            use dioxus::history::{History, MemoryHistory};
            use std::rc::Rc;
            fn app() -> Element {
                rsx! { Router::<PageRoute> {} }
            }
            dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
            let dom = VirtualDom::new(app);
            dom.provide_root_context(snapshot.clone());
            dom.provide_root_context(crate::Preloaded(snapshot));
            dom.provide_root_context(PageUnderTest(Rc::new(page)));
            dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
            Self::mounted(dom)
        }
        /// [`Live::page`], with commands answered by `answer` in place of
        /// the gateway.
        pub(crate) fn page_answering(
            snapshot: a206_core::Snapshot,
            page: impl Fn() -> Element + 'static,
            answer: impl Fn(&a206_core::Command) -> Option<a206_core::Reply> + 'static,
        ) -> Self {
            let live = Self::page(snapshot, page);
            live.dom
                .provide_root_context(crate::state::Answers(std::rc::Rc::new(answer)));
            live
        }
        /// The whole app at `path`, showing `snapshot` as if the gateway had
        /// sent it.
        pub(crate) fn app(path: &str, snapshot: a206_core::Snapshot) -> Self {
            use dioxus::history::{History, MemoryHistory};
            use std::rc::Rc;
            configured();
            dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
            let dom = VirtualDom::new(crate::App);
            dom.provide_root_context(
                Rc::new(MemoryHistory::with_initial_path(path)) as Rc<dyn History>
            );
            dom.provide_root_context(crate::Preloaded(snapshot));
            Self::mounted(dom)
        }
        /// [`Live::app`], with commands answered by `answer` in place of the
        /// gateway.
        pub(crate) fn app_answering(
            path: &str,
            snapshot: a206_core::Snapshot,
            answer: impl Fn(&a206_core::Command) -> Option<a206_core::Reply> + 'static,
        ) -> Self {
            use dioxus::history::{History, MemoryHistory};
            use std::rc::Rc;
            configured();
            dioxus::html::set_event_converter(Box::new(dioxus::html::SerializedHtmlEventConverter));
            let dom = VirtualDom::new(crate::App);
            dom.provide_root_context(
                Rc::new(MemoryHistory::with_initial_path(path)) as Rc<dyn History>
            );
            dom.provide_root_context(crate::Preloaded(snapshot));
            dom.provide_root_context(crate::state::Answers(Rc::new(answer)));
            Self::mounted(dom)
        }
        /// Let the page's tasks run, as the gateway's answers arrive, and
        /// render what they change.
        pub(crate) fn work(&mut self) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a test runtime");
            for _ in 0..4 {
                runtime.block_on(async {
                    let _quiet = tokio::time::timeout(
                        std::time::Duration::from_millis(50),
                        self.dom.wait_for_work(),
                    )
                    .await;
                });
                self.settle();
            }
        }
        /// Go to `route`, as a link to it would.
        pub(crate) fn go(&mut self, route: Route) {
            self.dom.in_scope(dioxus::core::ScopeId::ROOT, || {
                dioxus::router::root_router()
                    .expect("the app has a router")
                    .push(route);
            });
            self.settle();
        }
        /// Build `dom` and follow it from its first edits.
        fn mounted(mut dom: VirtualDom) -> Self {
            fn nothing() -> Element {
                rsx! {}
            }
            let mut live = Self {
                elements: std::collections::BTreeMap::new(),
                inside: std::collections::BTreeMap::new(),
                stack: Vec::new(),
                written: Vec::new(),
                dom: VirtualDom::new(nothing),
            };
            let first = dom.rebuild_to_vec();
            live.record(&first.edits);
            live.dom = dom;
            live.settle();
            live
        }
        /// A node the edits made: an id is used again once its node is gone.
        fn made(&mut self, id: usize) {
            self.elements.remove(&id);
            self.inside.remove(&id);
            self.stack.push(id);
        }
        /// Take the newest `count` nodes off the stack and put them in `inside`.
        fn place(&mut self, count: usize, inside: Option<usize>) {
            let from = self.stack.len().saturating_sub(count);
            for id in self.stack.split_off(from) {
                match inside {
                    Some(inside) => self.inside.insert(id, inside),
                    None => self.inside.remove(&id),
                };
            }
        }
        /// Forget `id` and everything inside it.
        fn gone(&mut self, id: usize) {
            let within = |mut node: usize, inside: &std::collections::BTreeMap<usize, usize>| {
                // A chain is as long as the document is deep.
                for _ in 0..inside.len() {
                    match inside.get(&node) {
                        Some(outer) if *outer == id => return true,
                        Some(outer) => node = *outer,
                        None => return false,
                    }
                }
                false
            };
            let leaving: Vec<usize> = self
                .inside
                .keys()
                .copied()
                .filter(|node| within(*node, &self.inside))
                .chain([id])
                .collect();
            for node in leaving {
                self.elements.remove(&node);
                self.inside.remove(&node);
            }
        }
        /// Follow the edits a host would apply, far enough to know which
        /// elements are in the document and what attributes they have.
        fn record(&mut self, edits: &[dioxus::core::Mutation]) {
            use dioxus::core::{AttributeValue, Mutation};
            for edit in edits {
                match edit {
                    Mutation::LoadTemplate { id, .. } | Mutation::CreatePlaceholder { id } => {
                        self.made(id.0);
                    }
                    Mutation::CreateTextNode { value, id } => {
                        self.made(id.0);
                        self.written.push(value.clone());
                    }
                    Mutation::SetText { value, .. } => self.written.push(value.clone()),
                    Mutation::PushRoot { id } => self.stack.push(id.0),
                    // A node inside a template belongs to the template's root,
                    // which is on top while the template is filled in.
                    Mutation::AssignId { id, .. } => {
                        self.elements.remove(&id.0);
                        match self.stack.last() {
                            Some(root) => self.inside.insert(id.0, *root),
                            None => self.inside.remove(&id.0),
                        };
                    }
                    Mutation::AppendChildren { id, m } => self.place(*m, Some(id.0)),
                    Mutation::ReplacePlaceholder { m, .. } => {
                        let root = self
                            .stack
                            .len()
                            .checked_sub(*m + 1)
                            .map(|at| self.stack[at]);
                        self.place(*m, root);
                    }
                    Mutation::InsertAfter { id, m } | Mutation::InsertBefore { id, m } => {
                        self.place(*m, self.inside.get(&id.0).copied());
                    }
                    Mutation::ReplaceWith { id, m } => {
                        self.place(*m, self.inside.get(&id.0).copied());
                        self.gone(id.0);
                    }
                    Mutation::Remove { id } => self.gone(id.0),
                    Mutation::SetAttribute {
                        name, value, id, ..
                    } => {
                        let element = self.elements.entry(id.0).or_default();
                        match value {
                            AttributeValue::Text(value) => {
                                element.insert(name, value.clone());
                            }
                            _ => {
                                element.remove(name);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        /// Run what is waiting, tasks included, until nothing more renders.
        pub(crate) fn settle(&mut self) {
            for _ in 0..32 {
                let edits = self.dom.render_immediate_to_vec().edits;
                if edits.is_empty() {
                    return;
                }
                self.record(&edits);
            }
            panic!("the page never stops rendering");
        }
        pub(crate) fn html(&self) -> String {
            dioxus_ssr::render(&self.dom)
        }
        /// The text the page has put into the document since this was last
        /// asked. Text that is already there is not written again, so what a
        /// change builds anew shows here.
        pub(crate) fn written(&mut self) -> Vec<String> {
            std::mem::take(&mut self.written)
        }
        /// The elements `pick` accepts, in the order they were made.
        fn found(
            &self,
            pick: impl Fn(&std::collections::BTreeMap<&'static str, String>) -> bool,
        ) -> Vec<dioxus::core::ElementId> {
            self.elements
                .iter()
                .filter(|(_, attributes)| pick(attributes))
                .map(|(id, _)| dioxus::core::ElementId(*id))
                .collect()
        }
        /// The elements whose classes hold every word of `classes` and none
        /// of its words that start with `!`.
        fn classed(&self, classes: &str) -> Vec<dioxus::core::ElementId> {
            self.found(|attributes| {
                let own: Vec<&str> = attributes
                    .get("class")
                    .map(|class| class.split_whitespace().collect())
                    .unwrap_or_default();
                classes
                    .split_whitespace()
                    .all(|word| match word.strip_prefix('!') {
                        Some(absent) => !own.contains(&absent),
                        None => own.contains(&word),
                    })
            })
        }
        fn one(&self, what: &str, found: Vec<dioxus::core::ElementId>) -> dioxus::core::ElementId {
            let matching: Vec<_> = found.iter().map(|id| self.elements.get(&id.0)).collect();
            assert_eq!(found.len(), 1, "elements for {what}: {matching:?}");
            found[0]
        }
        fn send(&mut self, name: &str, data: Box<dyn std::any::Any>, id: dioxus::core::ElementId) {
            let data = std::rc::Rc::new(dioxus::html::PlatformEventData::new(data))
                as std::rc::Rc<dyn std::any::Any>;
            self.dom
                .runtime()
                .handle_event(name, Event::new(data, true), id);
            self.settle();
        }
        fn click_on(&mut self, id: dioxus::core::ElementId) {
            self.send(
                "click",
                Box::new(dioxus::html::SerializedMouseData::default()),
                id,
            );
        }
        fn type_on(&mut self, id: dioxus::core::ElementId, text: &str) {
            self.send(
                "input",
                Box::new(dioxus::html::SerializedFormData::new(
                    text.to_owned(),
                    Vec::new(),
                )),
                id,
            );
        }
        /// Act on what the app shares as a `T`, as a control of its own
        /// would, and render what that changes.
        pub(crate) fn share<T: Clone + 'static>(&mut self, act: impl FnOnce(T)) {
            let shared = crate::state::provided::<T>(&self.dom).expect("the app shares it");
            self.dom
                .in_scope(dioxus::core::ScopeId::ROOT, || act(shared));
            self.settle();
        }
        /// Click the one element with `classes`; a word after `!` is a class
        /// it must not have.
        pub(crate) fn click(&mut self, classes: &str) {
            self.click_on(self.one(classes, self.classed(classes)));
        }
        /// Click the one element whose accessible name is `label`.
        pub(crate) fn click_named(&mut self, label: &str) {
            let found = self
                .found(|attributes| attributes.get("aria-label").is_some_and(|own| own == label));
            self.click_on(self.one(label, found));
        }
        /// Click the one element whose id ends with `ending`.
        pub(crate) fn click_id(&mut self, ending: &str) {
            let found = self.found(|attributes| {
                attributes
                    .get("id")
                    .is_some_and(|own| own.ends_with(ending))
            });
            self.click_on(self.one(ending, found));
        }
        /// Open the selector named `label` and choose its option `value`.
        pub(crate) fn choose(&mut self, label: &str, value: &str) {
            let selector = self.found(|attributes| {
                attributes.get("aria-label").is_some_and(|own| own == label)
                    && attributes.contains_key("aria-expanded")
            });
            self.click_on(self.one(label, selector));
            let option = self.found(|attributes| {
                attributes
                    .get("data-fc-value")
                    .is_some_and(|own| own == value)
                    && !attributes.contains_key("aria-expanded")
            });
            self.click_on(self.one(value, option));
        }
        /// Type `text` into the one field with `classes`.
        pub(crate) fn type_into(&mut self, classes: &str, text: &str) {
            self.type_on(self.one(classes, self.classed(classes)), text);
        }
        /// Type `text` into the field made `nth` (from 0) with `classes`.
        pub(crate) fn type_nth(&mut self, classes: &str, nth: usize, text: &str) {
            let found = self.classed(classes);
            assert!(found.len() > nth, "{} fields with {classes}", found.len());
            self.type_on(found[nth], text);
        }
        /// Check (`on`) or uncheck the box made `nth` (from 0) with
        /// `classes`, as a person's click would.
        pub(crate) fn check_nth(&mut self, classes: &str, nth: usize, on: bool) {
            let found = self.classed(classes);
            assert!(found.len() > nth, "{} boxes with {classes}", found.len());
            self.send(
                "change",
                Box::new(dioxus::html::SerializedFormData::new(
                    on.to_string(),
                    Vec::new(),
                )),
                found[nth],
            );
        }
        /// Type `text` into the first field made with `classes`.
        pub(crate) fn type_into_first(&mut self, classes: &str, text: &str) {
            let found = self.classed(classes);
            assert!(!found.is_empty(), "no field with {classes}");
            self.type_on(found[0], text);
        }
    }

    /// Loaded, connected client state showing `snapshot`.
    pub(crate) fn loaded_state(snapshot: a206_core::Snapshot) -> crate::State {
        crate::State {
            data: use_signal(|| snapshot),
            loaded: use_signal(|| true),
            connected: use_signal(|| true),
            gateway: use_signal(|| None),
            gateway_busy: use_signal(|| None),
            gateway_generation: use_signal(|| 0),
            status: use_signal(String::new),
            error: use_signal(|| None),
            outage: use_signal(|| None),
            theme: use_signal(|| ThemeChoice::from_design(Design::Helix)),
            appearance: use_signal(|| false),
            setup: use_signal(|| false),
            navigator: navigator(),
        }
    }

    #[component]
    fn ThreadView() -> Element {
        let fixture = use_context::<ThreadFixture>();
        let state = loaded_state(fixture.snapshot.clone());
        use_context_provider(|| state);
        use_context_provider(crate::conversation::Drafts::new);
        // The details of the fixture's choice are open with every section
        // open, so a test reads what is inside.
        let details = crate::conversation::Details {
            open: use_signal(|| fixture.details),
            expanded: use_signal(|| true),
        };
        use_context_provider(|| details);
        rsx! { Chat { id: fixture.id, split: fixture.split, message: fixture.message } }
    }

    /// A workspace whose columns follow `step` through `steps`.
    #[derive(Clone)]
    struct Relayout {
        snapshot: a206_core::Snapshot,
        id: Uuid,
        steps: Vec<Option<Columns>>,
        step: Signal<usize>,
        drafts: crate::conversation::Drafts,
    }

    #[derive(Clone, Debug, PartialEq, Routable)]
    enum RelayoutRoute {
        #[route("/")]
        RelayoutView {},
    }

    #[component]
    fn RelayoutView() -> Element {
        let fixture = use_context::<Relayout>();
        let state = loaded_state(fixture.snapshot.clone());
        use_context_provider(|| state);
        use_context_provider(|| fixture.drafts);
        let split = fixture.steps[(fixture.step)()].clone();
        rsx! { Chat { id: fixture.id, split, message: None } }
    }

    fn render_thread(fixture: ThreadFixture) -> String {
        fn fixture_app() -> Element {
            rsx! { Router::<FixtureRoute> {} }
        }
        let mut dom = VirtualDom::new(fixture_app);
        dom.provide_root_context(fixture);
        dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn split_view_keeps_each_conversations_subagents_in_its_details() {
        let parent = a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat);
        let mut child = a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat);
        child.parent = Some(parent.id);
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![parent.clone(), child.clone()];
        let fixture = ThreadFixture {
            snapshot,
            id: parent.id,
            split: Columns::of([child.id]),
            message: None,
            details: Some(parent.id),
        };
        // One dialog, for the conversation that was asked about.
        let html = render_thread(fixture.clone());
        let dialog = |html: &str| html.split("<dialog").nth(1).map(str::to_owned);
        let details = dialog(&html).expect("the parent's details are open");
        assert_eq!(details.matches(">Helpers<").count(), 1);
        assert!(details.contains(&child.title), "its helper is listed");
        assert!(!details.contains("No helpers yet"));
        let html = render_thread(ThreadFixture {
            details: Some(child.id),
            ..fixture
        });
        let details = dialog(&html).expect("the child's details are open");
        assert_eq!(details.matches(">Helpers<").count(), 1);
        assert!(details.contains("Delegated from"));
        assert!(details.contains("No helpers yet"));
    }

    #[test]
    fn loaded_deep_links_select_exact_threads_and_restore_split_selector() {
        let first = a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat);
        let second = a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat);
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![first.clone(), second.clone()];
        let fixture = ThreadFixture {
            snapshot,
            id: first.id,
            split: Columns::of([second.id]),
            message: None,
            details: None,
        };
        let html = render_thread(fixture.clone());
        assert_eq!(html.matches("aria-label=\"Message your agent\"").count(), 2);
        assert!(html.contains(&format!("Close {}", second.title)), "{html}");

        // A URL may never open the latest or first available thread as a fallback.
        let html = render_thread(ThreadFixture {
            id: Uuid::new_v4(),
            ..fixture.clone()
        });
        assert!(html.contains("Conversation unavailable"));
        assert!(!html.contains(&first.title));
        assert!(!html.contains(&second.title));
        let html = render_thread(ThreadFixture {
            split: Columns::of([Uuid::new_v4()]),
            ..fixture.clone()
        });
        assert!(html.contains("A conversation beside this one is unavailable"));
        assert_eq!(html.matches("aria-label=\"Message your agent\"").count(), 1);
        let html = render_thread(ThreadFixture {
            split: Columns::of([first.id]),
            ..fixture
        });
        assert_eq!(html.matches("aria-label=\"Message your agent\"").count(), 1);
    }

    #[test]
    fn up_to_four_conversations_open_side_by_side() {
        let threads: Vec<_> = (0..6)
            .map(|_| a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat))
            .collect();
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = threads.clone();
        let first = threads[0].id;
        let html = render_thread(ThreadFixture {
            snapshot: snapshot.clone(),
            id: first,
            split: Columns::of(threads[1..3].iter().map(|t| t.id)),
            message: None,
            details: None,
        });
        assert_eq!(html.matches("aria-label=\"Message your agent\"").count(), 3);
        // Each column beside the first can be closed, and one more added.
        assert!(html.contains(&format!("Close {}", threads[1].title)));
        assert!(html.contains(&format!("Close {}", threads[2].title)));
        assert!(html.contains("Add a column"));

        // A fourth fills the view: no more are offered, and extra ids are not shown.
        let html = render_thread(ThreadFixture {
            snapshot,
            id: first,
            split: Columns::of(threads[1..].iter().map(|t| t.id)),
            message: None,
            details: None,
        });
        assert_eq!(
            html.matches("aria-label=\"Message your agent\"").count(),
            Columns::MAX_VISIBLE
        );
        assert!(!html.contains("Add a column"));
        assert!(!html.contains(&format!("Close {}", threads[5].title)));
    }

    #[test]
    fn adding_and_closing_columns_keeps_unsent_drafts() {
        let threads: Vec<_> = (0..3)
            .map(|_| a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat))
            .collect();
        let [first, b, c] = [threads[0].id, threads[1].id, threads[2].id];
        let typed: std::collections::HashMap<Uuid, String> = threads
            .iter()
            .map(|t| (t.id, format!("unsent {}", Uuid::new_v4())))
            .collect();
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = threads;
        fn app() -> Element {
            rsx! { Router::<RelayoutRoute> {} }
        }
        let mut dom = VirtualDom::new(app);
        let (mut step, drafts) = dom.in_scope(ScopeId::ROOT, || {
            let drafts = crate::conversation::Drafts::new();
            for (id, text) in &typed {
                drafts.of(*id).text.set(text.clone());
            }
            (Signal::new(0), drafts)
        });
        // Add a column, close the one before the last, then close split view.
        let steps = vec![
            Columns::of([b]),
            Columns::of([b, c]),
            Columns::of([c]),
            None,
        ];
        let visible = [
            vec![first, b],
            vec![first, b, c],
            vec![first, c],
            vec![first],
        ];
        dom.provide_root_context(Relayout {
            snapshot,
            id: first,
            steps: steps.clone(),
            step,
            drafts,
        });
        dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
        dom.rebuild_in_place();
        for (index, shown) in visible.iter().enumerate() {
            if index > 0 {
                dom.in_scope(ScopeId::ROOT, || step.set(index));
                dom.render_immediate(&mut dioxus::core::NoOpMutations);
            }
            let html = dioxus_ssr::render(&dom);
            for id in shown {
                assert!(html.contains(&typed[id]), "step {index}: {html}");
            }
        }
        for (id, text) in &typed {
            let kept = dom.in_scope(ScopeId::ROOT, || drafts.of(*id).text.peek().clone());
            assert_eq!(&kept, text);
        }
    }

    #[test]
    fn columns_keep_order_without_repeats_and_read_old_split_links() {
        let [first, a, b] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let columns = Columns::of([a, first, a, b]).expect("not empty");
        assert_eq!(columns.beside(first), [a, b]);
        assert_eq!(Columns::of([]), None);
        // An address written for one split conversation still opens it.
        assert_eq!(
            format!("/conversations/{first}?split={a}")
                .parse::<Route>()
                .unwrap(),
            Route::Chat {
                gateway: None,
                id: first,
                split: Columns::of([a]),
                message: None
            }
        );
        assert!(format!("{a},").parse::<Columns>().is_err());
    }

    #[test]
    fn a_linked_message_is_marked_and_a_missing_one_offers_the_whole_conversation() {
        let mut thread = a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat);
        let linked = a206_core::Message::new(
            a206_core::Role::User,
            Uuid::new_v4().to_string(),
            0,
            thread.backend,
        );
        let other = a206_core::Message::new(
            a206_core::Role::User,
            Uuid::new_v4().to_string(),
            0,
            thread.backend,
        );
        thread.messages = vec![linked.clone(), other];
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread.clone()];
        let fixture = ThreadFixture {
            snapshot,
            id: thread.id,
            split: None,
            message: Some(linked.id),
            details: None,
        };
        let html = render_thread(fixture.clone());
        assert_eq!(html.matches("Linked message").count(), 1);
        let marker = html.find("Linked message").unwrap();
        let text = html.find(&linked.text).unwrap();
        assert!(marker < text, "the mark belongs to the linked message");
        assert!(!html.contains("Message unavailable"));

        let html = render_thread(ThreadFixture {
            message: Some(Uuid::new_v4()),
            ..fixture
        });
        assert!(html.contains("Message unavailable"));
        assert!(!html.contains("Linked message"));
        assert!(html.contains(&linked.text), "the conversation stays open");
        let whole = Route::chat(thread.id);
        assert!(html.contains(&format!("href=\"{whole}\"")));
    }

    #[test]
    fn a_running_native_conversation_takes_and_shows_steered_messages() {
        let mut thread = a206_core::Thread::new(Uuid::new_v4().to_string(), a206_core::Mode::Chat);
        let waiting = Uuid::new_v4().to_string();
        thread.state = a206_core::RunState::Running;
        thread.steering.push(a206_core::Message::new(
            a206_core::Role::User,
            waiting.clone(),
            0,
            a206_core::CodingBackend::Native,
        ));
        let mut snapshot = crate::empty_snapshot();
        snapshot.threads = vec![thread.clone()];
        let fixture = ThreadFixture {
            snapshot,
            id: thread.id,
            split: None,
            message: None,
            details: None,
        };
        let html = render_thread(fixture.clone());
        assert!(html.contains("Add to the running response"), "{html}");
        assert!(html.contains(&waiting) && html.contains("Read before its next step"));
        assert!(!html.contains("readonly"), "{html}");
        // Another engine's run cannot take messages while it works.
        let mut external = fixture;
        external.snapshot.threads[0].backend = a206_core::CodingBackend::ALL
            .into_iter()
            .find(|b| *b != a206_core::CodingBackend::Native)
            .unwrap();
        let html = render_thread(external);
        assert!(!html.contains("Add to the running response"));
        assert!(html.contains("readonly"), "{html}");
    }

    #[derive(Clone, Debug, PartialEq, Routable)]
    enum MessengerRoute {
        #[route("/")]
        MessengerView {},
    }

    #[component]
    fn MessengerView() -> Element {
        let snapshot = use_context::<a206_core::Snapshot>();
        let state = loaded_state(snapshot);
        use_context_provider(|| state);
        rsx! { crate::messengers::Messengers {} }
    }

    #[test]
    fn messenger_page_offers_to_allow_only_what_was_refused() {
        use a206_core::{
            MessengerConfig, MessengerKind, MessengerState, MessengerStatus, RefusedChat,
        };
        let id = || Uuid::new_v4().simple().to_string();
        let (allowed, other, sender, stranger, credential) = (id(), id(), id(), id(), id());
        let mut config = MessengerConfig::new(format!("m-{}", id()), MessengerKind::Telegram);
        config.enabled = true;
        config.credential = Some(credential.clone());
        config.allowed_chats.insert(allowed.clone());
        let refused = |chat: &str, sender: Option<&str>| RefusedChat {
            chat: chat.to_owned(),
            sender: sender.map(str::to_owned),
            title: None,
            count: 1,
            last_at: 0,
        };
        let mut snapshot = crate::empty_snapshot();
        snapshot.messengers = vec![MessengerStatus {
            name: config.name.clone(),
            state: MessengerState::Failed,
            refused: vec![
                refused(&allowed, Some(&sender)),
                refused(&other, None),
                // A sender in a chat that is not allowed is not offered.
                refused(&other, Some(&stranger)),
            ],
            ..MessengerStatus::default()
        }];
        snapshot.settings.messengers = vec![config.clone()];
        fn app() -> Element {
            rsx! { Router::<MessengerRoute> {} }
        }
        let mut dom = VirtualDom::new(app);
        dom.provide_root_context(snapshot);
        dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(&config.name) && html.contains(&credential));
        assert!(html.contains("Failed"));
        // One button each in the allow-list editors, plus one per refusal
        // that allowing would admit.
        assert_eq!(html.matches(">Allow chat<").count(), 2, "{html}");
        assert_eq!(html.matches(">Allow sender<").count(), 2, "{html}");
        assert!(html.contains(&stranger));
    }

    #[test]
    fn irc_messenger_cards_name_the_login_they_sign_in_with() {
        use a206_core::{MessengerConfig, MessengerKind};
        let id = || Uuid::new_v4().simple().to_string();
        let login = format!("bot{}", &id()[..8]);
        let mut config = MessengerConfig::new(format!("m-{}", id()), MessengerKind::Irc);
        config.login = Some(login.clone());
        config.endpoint = Some(format!("ircs://{}.test", id()));
        let mut snapshot = crate::empty_snapshot();
        snapshot.settings.messengers = vec![config];
        fn app() -> Element {
            rsx! { Router::<MessengerRoute> {} }
        }
        let mut dom = VirtualDom::new(app);
        dom.provide_root_context(snapshot);
        dom.provide_root_context(Rc::new(MemoryHistory::default()) as Rc<dyn History>);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(&format!("Signs in as {login}")), "{html}");
        // The login can be changed on the card, as credentials can.
        assert!(html.contains("Change login"), "{html}");
    }
}
