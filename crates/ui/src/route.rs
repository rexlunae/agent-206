//! Shared, typed navigation. Thread identity and split view have a single source of truth.
// Routable emits an unreachable fallback in its generated route parser.
#![allow(unreachable_code)]

use crate::pages::Gateway;
use crate::{
    PageFrame, Shell,
    activity::Activity,
    conversation::{Area as ChatArea, Start as Conversations, Workspace as Chat},
    imports::Imports,
    inbox::Inbox,
    memory::Memory,
    messengers::Messengers,
    operations::Work,
    pages::{Documents, Downloads, Extensions, Joshua, Overview as Workspace, Projects, Security},
    running::Running,
    schedules::Schedules,
    settings::{Appearance, Prompts, Providers, Tools},
    settings_hub::{Settings, SettingsArea},
    welcome::Welcome,
};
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
    #[route("/conversations/:id?:split&:message")]
    Chat {
        id: Uuid,
        split: Option<Columns>,
        message: Option<Uuid>,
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
    #[route("/agents")]
    Prompts {},
    #[route("/gateway")]
    Gateway {},
    /// A dialog over the page it was opened from, not a page of its own.
    #[route("/settings/appearance")]
    Appearance {},
    /// The Settings area lists its pages beside the one that is open.
    #[layout(SettingsArea)]
    #[route("/settings")]
    Settings {},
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
    #[end_layout]
    #[route("/:..segments")]
    NotFound { segments: Vec<String> },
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
            Self::Downloads {} => IconName::Download,
            Self::Extensions {} => IconName::Code,
            Self::Documents {} => IconName::File,
            Self::Memory { .. } => IconName::Bookmark,
            Self::Schedules {} => IconName::Calendar,
            Self::Settings {} | Self::Appearance {} => IconName::Settings,
            Self::Prompts {} => IconName::User,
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
    /// use. Gateway and Settings are in the sidebar's footer.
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
            section(Some("Agents"), vec![Self::Prompts {}, Self::Schedules {}]),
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
            _ if self.is_current(shown) => NavCurrent::Page,
            _ => NavCurrent::No,
        }
    }
    /// Every page: the sidebar's, then Gateway and Settings from its footer,
    /// then the pages of the Settings area.
    pub(crate) fn pages() -> impl Iterator<Item = Self> {
        Self::navigation()
            .into_iter()
            .flat_map(|section| section.items)
            .chain([Self::Gateway {}, Self::Settings {}])
            .chain(
                crate::settings_hub::sections()
                    .into_iter()
                    .flat_map(|section| section.items),
            )
    }
    /// Whether this page is part of the Settings area.
    pub(crate) fn is_settings(&self) -> bool {
        *self == Self::Settings {}
            || crate::settings_hub::sections()
                .into_iter()
                .any(|section| section.items.contains(self))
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
            Self::Downloads {} => "Downloads",
            Self::Extensions {} => "Extensions",
            Self::Documents {} => "Files & git",
            Self::Memory { .. } => "Memory",
            Self::Schedules {} => "Schedules",
            Self::Settings {} => "Settings",
            Self::Appearance {} => "Appearance",
            Self::Prompts {} => "Agents",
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
    fn settings_pages_exclude_the_appearance_dialog_and_cover_every_section() {
        let pages: Vec<Route> = Route::pages().collect();
        // Appearance is a dialog over the page it was opened from, so it is
        // never a page of its own, in Settings or anywhere else.
        assert!(
            !pages.contains(&Route::Appearance {}),
            "Appearance must not be a page: {pages:?}"
        );
        assert!(!Route::Appearance {}.is_settings());
        for section in crate::settings_hub::sections() {
            for route in section.items {
                assert!(pages.contains(&route), "{route} is not a page");
                assert!(route.is_settings(), "{route} is not settings");
            }
        }
        assert!(Route::Settings {}.is_settings());
        // Gateway is reached from the sidebar's footer, not from Settings.
        assert!(pages.contains(&Route::Gateway {}));
        assert!(!Route::Gateway {}.is_settings());
        assert!(!Route::Workspace {}.is_settings());
    }

    #[test]
    fn conversation_addresses_round_trip_and_reject_malformed_identity() {
        let id = Uuid::new_v4();
        let split = Uuid::new_v4();
        for route in [
            Route::Chat {
                id,
                split: None,
                message: None,
            },
            Route::Chat {
                id,
                split: Columns::of([split]),
                message: None,
            },
            Route::Chat {
                id,
                split: None,
                message: Some(split),
            },
            Route::Chat {
                id,
                split: Columns::of([split]),
                message: Some(id),
            },
            Route::Chat {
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
                &a206_core::GatewayConnection {
                    target: a206_core::GatewayTarget::Local,
                },
            )
            .unwrap();
            crate::configure(root, None);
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
        let pane = "id=\"conversation-details\"";
        assert!(!dioxus_ssr::render(&dom).contains(pane));

        let crate::conversation::Details {
            mut open,
            mut expanded,
        } = crate::state::provided(&dom).expect("the shell provides the details pane's state");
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
        let html = shown(&mut || open.set(true));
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
        let html = shown(&mut || open.set(false));
        assert!(!html.contains(pane), "{html}");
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
            "/settings",
            "/gateway",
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
            assert_eq!(sidebar.matches("<li").count(), 15, "{path}: {sidebar}");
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

    #[test]
    fn import_deep_link_offers_the_review_action() {
        let (dom, history) = app_at("/settings/import");
        let html = dioxus_ssr::render(&dom);
        assert_eq!(history.current_route(), "/settings/import");
        assert!(html.contains(">Import</h1>"));
        assert!(html.contains("Preview import"));
        assert!(html.contains("Settings directory"));
        assert!(html.contains("Import source tool"));
        assert!(html.contains("RustyClaw"));
        assert!(html.contains("gateway host"));
    }

    #[test]
    fn shared_router_renders_initial_page_and_back_forward_history() {
        let (mut dom, history) = app_at("/connections");
        let initial = dioxus_ssr::render(&dom);
        assert!(initial.contains(">Connections</h1>"));
        // The pane marks the page; the sidebar marks the area it is part of.
        assert!(initial.contains(SETTINGS_PANE));
        assert!(initial.contains("href=\"/connections\" aria-current=\"page\""));
        assert!(initial.contains("href=\"/settings\" aria-current=\"true\""));
        let router = dom.in_scope(ScopeId::ROOT, || dioxus::router::root_router().unwrap());
        dom.in_scope(ScopeId::ROOT, || {
            router.push(Route::Projects {});
        });
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(history.current_route(), "/projects");
        assert!(dioxus_ssr::render(&dom).contains(">Projects</h1>"));
        dom.in_scope(ScopeId::ROOT, || router.go_back());
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(history.current_route(), "/connections");
        assert!(dioxus_ssr::render(&dom).contains(">Connections</h1>"));
        dom.in_scope(ScopeId::ROOT, || router.go_forward());
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(history.current_route(), "/projects");
        assert!(dioxus_ssr::render(&dom).contains(">Projects</h1>"));
        // The shell remains mounted: existing navigation history survives another page.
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
    fn the_settings_area_lists_its_pages_beside_the_one_open() {
        let (mut dom, history) = app_at("/settings");
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(">General</h1>"));
        let pane = html
            .split(SETTINGS_PANE)
            .nth(1)
            .unwrap()
            .split("</aside>")
            .next()
            .unwrap();
        for title in ["Connections & services", "Agents", "Security & setup"] {
            assert!(
                pane.replace("&amp;", "&")
                    .replace("&#38;", "&")
                    .contains(title),
                "missing section {title}"
            );
        }
        // The sidebar offers Settings and the gateway's status, not the pages.
        let sidebar = html
            .split("aria-label=\"Workspace navigation\"")
            .nth(1)
            .unwrap()
            .split("</nav>")
            .next()
            .unwrap();
        assert_eq!(sidebar.matches("href=\"/settings\"").count(), 1);
        assert_eq!(sidebar.matches("href=\"/gateway\"").count(), 1);
        assert!(pane.contains("href=\"/settings\" aria-current=\"page\""));
        for path in [
            "/connections",
            "/messengers",
            "/joshua",
            "/settings/tools",
            "/settings/security",
            "/settings/import",
            "/welcome",
        ] {
            assert!(
                pane.contains(&format!("href=\"{path}\"")),
                "the pane does not list {path}"
            );
            assert!(
                !sidebar.contains(&format!("href=\"{path}\"")),
                "sidebar still contains {path}"
            );
            assert!(path.parse::<Route>().unwrap().is_settings());
        }
        // Appearance opens as a dialog from General, never as a page.
        assert!(!html.contains("href=\"/settings/appearance\""));
        assert!(html.contains("aria-haspopup=\"dialog\""));
        let router = dom.in_scope(ScopeId::ROOT, || dioxus::router::root_router().unwrap());
        dom.in_scope(ScopeId::ROOT, || {
            router.push(Route::Security {});
        });
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        let child = dioxus_ssr::render(&dom);
        assert!(child.contains(">Security</h1>") && child.contains(SETTINGS_PANE));
        assert!(child.contains("href=\"/settings/security\" aria-current=\"page\""));
        assert!(child.contains("href=\"/settings\" aria-current=\"true\""));
        assert_eq!(
            child.matches("<header class=\"fc-page__header").count(),
            1,
            "{child}"
        );
        dom.in_scope(ScopeId::ROOT, || router.go_back());
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert_eq!(history.current_route(), "/settings");
        assert!(dioxus_ssr::render(&dom).contains(">General</h1>"));
        // Leaving the area leaves its pane behind.
        dom.in_scope(ScopeId::ROOT, || {
            router.push(Route::Gateway {});
        });
        dom.render_immediate(&mut dioxus::core::NoOpMutations);
        let gateway = dioxus_ssr::render(&dom);
        assert!(gateway.contains(">Gateway</h1>") && !gateway.contains(SETTINGS_PANE));
    }

    #[test]
    fn the_setup_checklist_is_a_settings_page() {
        let (dom, history) = app_at("/welcome");
        let html = dioxus_ssr::render(&dom);

        assert_eq!(history.current_route(), "/welcome");
        assert!(html.contains(">Get started</h1>"));
        assert!(html.contains(SETTINGS_PANE));
        assert!(html.contains("href=\"/welcome\" aria-current=\"page\""));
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
        assert!(html.contains("Use this computer"));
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
        // Every details section starts open, so a test reads what is inside.
        let details = crate::conversation::Details {
            open: use_signal(|| false),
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
        let html = render_thread(ThreadFixture {
            snapshot,
            id: parent.id,
            split: Columns::of([child.id]),
            message: None,
        });
        assert_eq!(html.matches(">Subagents<").count(), 2, "{html}");
        assert!(html.contains("Delegated from"), "{html}");
        assert!(html.contains("No subagents yet"), "{html}");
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
        let whole = Route::Chat {
            id: thread.id,
            split: None,
            message: None,
        };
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
