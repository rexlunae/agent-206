//! The places the window shows and how the rail groups them.
use a206_core::app;
use future_css_gpui::IconName;
use uuid::Uuid;

/// One page of the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Home,
    /// The conversation list, with one conversation open when it names one.
    Chat(Option<Uuid>),
    Inbox,
    Projects,
    /// The work board, of one project when it names one.
    Work(Option<Uuid>),
    Running,
    Activity,
    Agents,
    Schedules,
    Graphs,
    Extensions,
    /// What agents remember, of one project when it names one.
    Memory(Option<Uuid>),
    /// The files and changes, of one project when it names one.
    Files(Option<Uuid>),
    /// Model browser organized by source (Hugging Face, OpenFace), optionally targeting a Joshua engine.
    Models(Option<Uuid>),
    Downloads,
    Settings(Section),
}

/// A page of Settings, listed beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    General,
    Appearance,
    Gateway,
    Connections,
    Joshua,
    Messengers,
    Tools,
    Security,
}

impl Section {
    pub const ALL: [Self; 8] = [
        Self::General,
        Self::Appearance,
        Self::Gateway,
        Self::Connections,
        Self::Joshua,
        Self::Messengers,
        Self::Tools,
        Self::Security,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Gateway => "Gateway",
            Self::Connections => "Providers",
            Self::Joshua => "Joshua",
            Self::Messengers => "Messengers",
            Self::Tools => "Commands & git",
            Self::Security => "Vault & security",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Settings,
            Self::Appearance => IconName::Sun,
            Self::Gateway => IconName::Globe,
            Self::Connections => IconName::Sparkles,
            Self::Joshua => IconName::Code,
            Self::Messengers => IconName::Mail,
            Self::Tools => IconName::Terminal,
            Self::Security => IconName::Lock,
        }
    }

    /// The group heading it is listed under.
    pub fn group(self) -> &'static str {
        match self {
            Self::General | Self::Appearance => "App",
            Self::Gateway | Self::Connections | Self::Joshua | Self::Messengers => {
                "Connections & services"
            }
            Self::Tools | Self::Security => "Access & data",
        }
    }

    pub fn to_app_place(self) -> app::Place {
        match self {
            Self::General => app::Place::General,
            Self::Appearance => app::Place::Appearance,
            Self::Gateway => app::Place::Gateway,
            Self::Connections => app::Place::Connections,
            Self::Joshua => app::Place::Joshua,
            Self::Messengers => app::Place::Messengers,
            Self::Tools => app::Place::Tools,
            Self::Security => app::Place::Security,
        }
    }
}

/// A group of rail entries; the first has no heading.
pub struct Group {
    pub heading: Option<&'static str>,
    pub places: &'static [Place],
}

pub const RAIL: [Group; 4] = [
    Group {
        heading: None,
        places: &[Place::Home, Place::Chat(None), Place::Inbox],
    },
    Group {
        heading: Some("Work"),
        places: &[
            Place::Projects,
            Place::Work(None),
            Place::Running,
            Place::Activity,
        ],
    },
    Group {
        heading: Some("Agents"),
        places: &[Place::Agents, Place::Schedules, Place::Graphs],
    },
    Group {
        heading: Some("Library"),
        places: &[
            Place::Extensions,
            Place::Memory(None),
            Place::Files(None),
            Place::Models(None),
            Place::Downloads,
        ],
    },
];

impl Place {
    /// Whether a window has it: one of a `sealed` environment lacks what an
    /// environment's gateway refuses to keep (ENV-004), and its gateway
    /// starts and stops with the environment.
    pub fn is_in(self, sealed: bool) -> bool {
        let unsealed = matches!(
            self,
            Self::Agents
                | Self::Models(_)
                | Self::Downloads
                | Self::Settings(Section::Gateway | Section::Joshua)
        );
        !(sealed && unsealed)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Chat(_) => "Chat",
            Self::Inbox => "Inbox",
            Self::Projects => "Projects",
            Self::Work(_) => "Work board",
            Self::Running => "Running",
            Self::Activity => "Activity",
            Self::Agents => "Agents",
            Self::Schedules => "Schedules",
            Self::Graphs => "Graphs",
            Self::Extensions => "Extensions",
            Self::Memory(_) => "Memory",
            Self::Files(_) => "Files & git",
            Self::Models(_) => "Models",
            Self::Downloads => "Downloads",
            Self::Settings(_) => "Settings",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Home => IconName::Home,
            Self::Chat(_) => IconName::Send,
            Self::Inbox => IconName::Bell,
            Self::Projects => IconName::Folder,
            Self::Work(_) => IconName::Check,
            Self::Running => IconName::Play,
            Self::Activity => IconName::Clock,
            Self::Agents => IconName::User,
            Self::Schedules => IconName::Calendar,
            Self::Graphs => IconName::GitBranch,
            Self::Extensions => IconName::Sparkles,
            Self::Memory(_) => IconName::Bookmark,
            Self::Files(_) => IconName::File,
            Self::Models(_) => IconName::Globe,
            Self::Downloads => IconName::Download,
            Self::Settings(_) => IconName::Settings,
        }
    }

    /// The page that shows what the gateway calls `place`, opened on the
    /// conversation or project `id`. `None` when that id is missing or
    /// malformed. Which agent the Agents page opens on is for
    /// [`crate::pages::Shell::show`].
    pub fn of(place: app::Place, id: Option<&str>) -> Option<Self> {
        // Agents are named in words, not by a `Uuid`.
        if place == app::Place::Agent {
            return Some(Self::Agents);
        }
        let named = id.map(str::parse::<Uuid>).transpose().ok()?;
        Some(match place {
            app::Place::Home => Self::Home,
            app::Place::Conversations => Self::Chat(None),
            app::Place::Conversation => Self::Chat(Some(named?)),
            app::Place::Waiting => Self::Inbox,
            app::Place::Projects => Self::Projects,
            app::Place::Work => Self::Work(named),
            app::Place::Running => Self::Running,
            app::Place::Activity => Self::Activity,
            app::Place::Agents | app::Place::Agent => Self::Agents,
            app::Place::Schedules => Self::Schedules,
            app::Place::Graphs => Self::Graphs,
            app::Place::Extensions => Self::Extensions,
            app::Place::Memory => Self::Memory(named),
            app::Place::Documents => Self::Files(named),
            app::Place::Models => Self::Models(named),
            app::Place::Downloads => Self::Downloads,
            app::Place::General => Self::Settings(Section::General),
            app::Place::Appearance => Self::Settings(Section::Appearance),
            app::Place::Connections => Self::Settings(Section::Connections),
            app::Place::Messengers => Self::Settings(Section::Messengers),
            app::Place::Joshua => Self::Settings(Section::Joshua),
            app::Place::Tools => Self::Settings(Section::Tools),
            app::Place::Security => Self::Settings(Section::Security),
            app::Place::Gateway => Self::Settings(Section::Gateway),
            // A dialog over it.
            app::Place::Import => Self::Settings(Section::Connections),
        })
    }

    /// The page a preview names: a rail label, or "settings:<section>".
    #[cfg(any(test, feature = "preview"))]
    pub fn named(page: &str) -> Option<Self> {
        if let Some(section) = page.strip_prefix("settings:") {
            return Section::ALL
                .into_iter()
                .find(|s| s.label().eq_ignore_ascii_case(section))
                .map(Self::Settings);
        }
        RAIL.iter()
            .flat_map(|group| group.places.iter().copied())
            .find(|place| place.label().eq_ignore_ascii_case(page))
    }

    /// The canonical [`a206_core::app::Place`] (and optional target ID) shown
    /// by this workspace page, for matching open `app_requests` (APP-031/032).
    pub fn to_app_place(self) -> (app::Place, Option<String>) {
        match self {
            Self::Home => (app::Place::Home, None),
            Self::Chat(Some(id)) => (app::Place::Conversation, Some(id.to_string())),
            Self::Chat(None) => (app::Place::Conversations, None),
            Self::Inbox => (app::Place::Waiting, None),
            Self::Projects => (app::Place::Projects, None),
            Self::Work(id) => (app::Place::Work, id.map(|id| id.to_string())),
            Self::Running => (app::Place::Running, None),
            Self::Activity => (app::Place::Activity, None),
            Self::Agents => (app::Place::Agents, None),
            Self::Schedules => (app::Place::Schedules, None),
            Self::Graphs => (app::Place::Graphs, None),
            Self::Extensions => (app::Place::Extensions, None),
            Self::Memory(id) => (app::Place::Memory, id.map(|id| id.to_string())),
            Self::Files(id) => (app::Place::Documents, id.map(|id| id.to_string())),
            Self::Models(_) => (app::Place::Models, None),
            Self::Downloads => (app::Place::Downloads, None),
            Self::Settings(section) => (section.to_app_place(), None),
        }
    }

    /// Whether a rail entry for `self` is the page `shown`, or its area.
    pub fn is_current(self, shown: Place) -> bool {
        match (self, shown) {
            (Self::Chat(_), Self::Chat(_))
            | (Self::Work(_), Self::Work(_))
            | (Self::Memory(_), Self::Memory(_))
            | (Self::Files(_), Self::Files(_))
            | (Self::Models(_), Self::Models(_))
            | (Self::Settings(_), Self::Settings(_)) => true,
            (a, b) => a == b,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_app_place_maps_to_a_gpui_page_including_models() {
        let id = Uuid::new_v4().to_string();
        for place in app::Place::ALL {
            let arg = match place.takes() {
                app::Takes::Nothing => None,
                app::Takes::Conversation => Some(id.as_str()),
                app::Takes::Agent => Some("coder"),
                app::Takes::Project => Some(id.as_str()),
            };
            let mapped = Place::of(place, arg).expect("every app::Place maps to GPUI");
            if place == app::Place::Models {
                assert_eq!(mapped, Place::Models(None));
                assert_eq!(mapped.to_app_place(), (app::Place::Models, None));
            }
        }
    }
}
