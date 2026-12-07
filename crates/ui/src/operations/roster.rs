//! The project's reporting tree, from parent and team relationships.
use crate::route::Route;
use a206_core::{RunState, Thread};
use fc_dioxus::prelude::*;
use uuid::Uuid;

/// Every conversation of the project; `manager` is its coordinator.
#[component]
pub(super) fn Organization(roster: Vec<Thread>, manager: Uuid) -> Element {
    rsx! { Card {
        CardHeader {
            CardTitle { "Project organization" }
            CardSubtitle { "The reporting tree is derived from parent and team relationships on existing conversations." }
        }
        CardBody {
            if roster.is_empty() {
                EmptyState {
                    compact: true,
                    title: rsx! { "Coordinator conversation unavailable" },
                    body: rsx! { "Open the project to create or restore its coordinator conversation." }
                }
            }
            Stack {
                for thread in &roster {
                    RosterEntry {
                        key: "{thread.id}",
                        thread: thread.clone(),
                        parent: thread.parent.and_then(|id| roster.iter().find(|candidate| candidate.id == id)).map(|parent| parent.title.clone()),
                        manager: thread.id == manager,
                    }
                }
            }
        }
    } }
}

/// One conversation: whom it reports to, its profile, team and state.
#[component]
fn RosterEntry(thread: Thread, parent: Option<String>, manager: bool) -> Element {
    let profile = thread.profile.as_ref().map(|profile| profile.name.clone());
    let team = thread
        .team
        .as_ref()
        .map(|team| format!("{} · {:?}", team.name, team.role));
    rsx! {
        Card { variant: CardVariant::Subtle,
            CardBody {
                Cluster { justify: ClusterJustify::Between,
                    Stack {
                        strong { "{thread.title}" }
                        Cluster {
                            if manager { Badge { tone: BadgeTone::Accent, "Project coordinator" } }
                            if let Some(profile) = profile { Badge { tone: BadgeTone::Info, "{profile}" } }
                            if let Some(team) = team { Badge { tone: BadgeTone::Accent, "{team}" } }
                            Badge { tone: if thread.state == RunState::Failed { BadgeTone::Danger } else { BadgeTone::Neutral }, "{thread.state:?}" }
                        }
                        Text { tone: TextTone::Muted,
                            if let Some(parent) = parent { "Reports to {parent}" } else { "Top-level conversation" }
                        }
                    }
                    LinkButton {
                        variant: ButtonVariant::Secondary,
                        href: Route::Chat { id: thread.id, split: None, message: None }.to_string(),
                        "Open conversation"
                    }
                }
            }
        }
    }
}
