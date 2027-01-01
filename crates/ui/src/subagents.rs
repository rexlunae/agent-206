//! Where a conversation sits among its delegated conversations: the one it was
//! delegated from and the tree of helpers below it, each with its state and
//! what it was given beside what its parent held (RUN-057).
use crate::{State, route::Route};
use a206_core::RunState;
use a206_core::helpers::{self, Helper};
use fc_dioxus::prelude::*;
use uuid::Uuid;

fn state(state: &RunState) -> (BadgeTone, &'static str) {
    match state {
        RunState::Idle => (BadgeTone::Neutral, "Idle"),
        RunState::Running => (BadgeTone::Info, "Running"),
        RunState::Cancelling => (BadgeTone::Warning, "Cancelling"),
        RunState::Complete => (BadgeTone::Success, "Done"),
        RunState::Failed => (BadgeTone::Danger, "Failed"),
        RunState::Cancelled => (BadgeTone::Neutral, "Cancelled"),
    }
}

/// Where conversation `thread` was delegated from, if it was: the id and
/// title of that conversation, or `None` once it no longer exists.
type Delegator = Option<Option<(Uuid, String)>>;

/// The conversation `thread` was delegated from and the subagents below it.
#[component]
pub(crate) fn Subagents(thread: Uuid) -> Element {
    let state = use_context::<State>();
    // Read when the snapshot changes; the tree renders again only when a
    // subagent's title, state or place in it does.
    let tree = use_memo(use_reactive!(|thread| {
        let snapshot = state.data.read();
        let delegator: Delegator = snapshot
            .thread(thread)
            .and_then(|t| t.parent)
            .map(|parent| snapshot.thread(parent).map(|p| (p.id, p.title.clone())));
        let below = helpers::tree(&snapshot, thread);
        (delegator, below)
    }));
    let (delegator, below) = tree();
    rsx! { Stack {
        h3 { "Helpers" }
        match delegator {
            Some(Some((parent, title))) => rsx! { Text { tone: TextTone::Muted, "Delegated from "
                LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: Route::chat(parent).to_string(), "{title}" }
            } },
            Some(None) => rsx! { Text { tone: TextTone::Muted, "Delegated from a conversation that no longer exists." } },
            None => rsx! {},
        }
        if below.is_empty() {
            Text { tone: TextTone::Muted, "No helpers yet." }
        } else {
            NavList { Branch { nodes: below.clone() } }
            Disclosure { summary: rsx! { "What each helper was given" },
                Stack { Grants { nodes: below } }
            }
        }
    } }
}

#[component]
fn Branch(nodes: Vec<Helper>) -> Element {
    rsx! {
        for node in nodes {
            { let (tone, label) = self::state(&node.state);
              rsx! { NavLink { key: "{node.id}", label: node.title.clone(), href: Route::chat(node.id).to_string(),
                  meta: rsx! { Badge { tone, "{label}" } " " Badge { tone: BadgeTone::Accent, "{node.mode.label()}" }
                      if let Some(agent) = &node.works_as { " " Badge { "As {agent}" } }
                      if node.more { " " Badge { "More helpers inside" } } },
                  nested: (!node.below.is_empty()).then(|| rsx! { NavList { nested: true, Branch { nodes: node.below.clone() } } }),
              } }
            }
        }
    }
}

/// Each helper of the tree, depth first, with what it was given beside
/// what its parent held.
#[component]
fn Grants(nodes: Vec<Helper>) -> Element {
    rsx! {
        for node in nodes {
            {
                let given = node.given.lines().join(". ");
                rsx! { Text { key: "{node.id}", strong { "{node.title}" } ": {given}." } }
            }
            Grants { nodes: node.below.clone() }
        }
    }
}

mod card;
pub(crate) use card::HelperCard;

#[cfg(test)]
mod tests;
