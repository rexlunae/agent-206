//! Journal events with an icon each and the page or settings dialog section
//! that shows what changed; the words are the clients' shared ones.
use crate::{overlays::SettingsSection, route::Route};
use a206_core::{EventKind, RunState, Snapshot, app::Place, words::event_words};
use fc_dioxus::prelude::*;

/// Where an activity row leads when clicked.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Link {
    Page(Route),
    Settings(SettingsSection),
}
impl Link {
    /// The page or settings section that shows `place`.
    fn to(place: Place, id: Option<&str>) -> Option<Self> {
        Some(match place {
            Place::Connections => Self::Settings(SettingsSection::Connections),
            Place::Gateway => Self::Settings(SettingsSection::Gateway),
            Place::Messengers => Self::Settings(SettingsSection::Messengers),
            Place::Joshua => Self::Settings(SettingsSection::Joshua),
            place => Self::Page(Route::of_place(place, id)?),
        })
    }
}

/// One journal event in words, with the destination that shows it.
pub(super) struct Entry {
    pub(super) icon: IconName,
    pub(super) text: String,
    pub(super) link: Option<Link>,
}

pub(super) fn describe(kind: &EventKind, snapshot: &Snapshot) -> Entry {
    let words = event_words(kind, snapshot);
    Entry {
        icon: icon(kind),
        text: words.text,
        link: words
            .place
            .and_then(|(place, id)| Link::to(place, id.as_deref())),
    }
}

fn icon(kind: &EventKind) -> IconName {
    match kind {
        EventKind::ThreadChanged { .. } => IconName::Sparkles,
        EventKind::ThreadCreated { .. } | EventKind::ExtensionChanged { .. } => IconName::Plus,
        EventKind::ThreadRenamed { .. } | EventKind::WorkItemChanged { .. } => IconName::Edit,
        EventKind::ThreadDeleted { .. } => IconName::Trash,
        EventKind::RunEnded { state, .. } => match state {
            RunState::Failed => IconName::Error,
            RunState::Cancelled => IconName::Close,
            RunState::Complete => IconName::Check,
            RunState::Idle | RunState::Running | RunState::Cancelling => IconName::Info,
        },
        EventKind::BackendActivity { .. }
        | EventKind::JoshuaChanged { .. }
        | EventKind::JoshuaRemoved { .. } => IconName::Terminal,
        EventKind::ApprovalRequested { .. } => IconName::Bell,
        EventKind::ApprovalResolved { .. }
        | EventKind::PromptResolved { .. }
        | EventKind::AppRequestSettled { .. }
        | EventKind::GoalChanged { .. } => IconName::Check,
        EventKind::PromptRequested { .. } | EventKind::AppRequested { .. } => IconName::Help,
        EventKind::CatalogChanged { .. } => IconName::Refresh,
        EventKind::DownloadChanged(_) => IconName::Download,
        EventKind::SettingsChanged => IconName::Settings,
        EventKind::ProjectChanged { .. } => IconName::Folder,
        EventKind::MessengerChanged { .. } => IconName::Send,
        EventKind::McpServerChanged { .. } => IconName::Code,
        EventKind::JobChanged { .. } => IconName::Clock,
        EventKind::GraphChanged { .. } => IconName::GitBranch,
    }
}
