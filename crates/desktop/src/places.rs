//! The places the window shows and how the rail groups them.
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
    Work,
    Running,
    Activity,
    Agents,
    Schedules,
    Graphs,
    Extensions,
    Memory,
    Files,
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
    Import,
}

impl Section {
    pub const ALL: [Self; 9] = [
        Self::General,
        Self::Appearance,
        Self::Gateway,
        Self::Connections,
        Self::Joshua,
        Self::Messengers,
        Self::Tools,
        Self::Security,
        Self::Import,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Gateway => "Gateway",
            Self::Connections => "Model providers",
            Self::Joshua => "Joshua",
            Self::Messengers => "Messengers",
            Self::Tools => "Commands & git",
            Self::Security => "Vault & security",
            Self::Import => "Import",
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
            Self::Import => IconName::Upload,
        }
    }

    /// The group heading it is listed under.
    pub fn group(self) -> &'static str {
        match self {
            Self::General | Self::Appearance => "App",
            Self::Gateway | Self::Connections | Self::Joshua | Self::Messengers => {
                "Connections & services"
            }
            Self::Tools | Self::Security | Self::Import => "Access & data",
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
            Place::Work,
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
            Place::Memory,
            Place::Files,
            Place::Downloads,
        ],
    },
];

impl Place {
    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Chat(_) => "Chat",
            Self::Inbox => "Inbox",
            Self::Projects => "Projects",
            Self::Work => "Work board",
            Self::Running => "Running",
            Self::Activity => "Activity",
            Self::Agents => "Agents",
            Self::Schedules => "Schedules",
            Self::Graphs => "Graphs",
            Self::Extensions => "Extensions",
            Self::Memory => "Memory",
            Self::Files => "Files & git",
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
            Self::Work => IconName::Check,
            Self::Running => IconName::Play,
            Self::Activity => IconName::Clock,
            Self::Agents => IconName::User,
            Self::Schedules => IconName::Calendar,
            Self::Graphs => IconName::GitBranch,
            Self::Extensions => IconName::Sparkles,
            Self::Memory => IconName::Bookmark,
            Self::Files => IconName::File,
            Self::Downloads => IconName::Download,
            Self::Settings(_) => IconName::Settings,
        }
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

    /// Whether a rail entry for `self` is the page `shown`, or its area.
    pub fn is_current(self, shown: Place) -> bool {
        match (self, shown) {
            (Self::Chat(_), Self::Chat(_)) | (Self::Settings(_), Self::Settings(_)) => true,
            (a, b) => a == b,
        }
    }

    /// Whether the page comes with a list beside it, so the rail shrinks to
    /// its icons.
    pub fn brings_a_list(self) -> bool {
        matches!(self, Self::Chat(_) | Self::Settings(_))
    }
}
