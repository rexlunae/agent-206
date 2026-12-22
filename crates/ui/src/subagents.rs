//! Where a conversation sits among its delegated conversations: the one it was
//! delegated from and the tree of helpers below it, each with its state and
//! what it was given beside what its parent held (RUN-057).
use crate::{State, route::Route};
use a206_core::{Capability, Mode, RunState, Snapshot, Thread};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;

/// Levels nested in one view. Deeper subagents are not dropped: the last
/// level shown says it has more, and opening it shows the next levels.
const LEVELS: usize = 6;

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

/// A subagent as the tree shows it: its state, and the subagents delegated
/// from it down to the last level one view shows.
#[derive(Debug, Clone, PartialEq)]
struct Node {
    id: Uuid,
    title: String,
    state: RunState,
    mode: Mode,
    /// The agent it works as, by name, for an agent's helper.
    works_as: Option<String>,
    /// What it was given and what its parent held.
    given: Grant,
    below: Vec<Node>,
    /// It has subagents deeper than one view shows; opening it shows them.
    more: bool,
}

/// A helper's capabilities and named tools beside its parent's.
#[derive(Debug, Clone, PartialEq)]
struct Grant {
    capabilities: BTreeSet<Capability>,
    held: BTreeSet<Capability>,
    /// The tools its delegator named; `None` when the user started it.
    tools: Option<BTreeSet<String>>,
}
impl Grant {
    fn of(thread: &Thread, held: BTreeSet<Capability>) -> Self {
        Self {
            capabilities: thread.grant.capabilities.clone(),
            held,
            tools: thread.named_tools.clone(),
        }
    }
    /// One line: what it was given, what its parent holds now (the
    /// parent's grant may have changed since), and the tools named for it.
    /// A named tool is only a request: the gateway still denies one whose
    /// capabilities the helper lacks.
    fn line(&self) -> String {
        let list = |caps: &BTreeSet<Capability>| {
            if caps.is_empty() {
                "nothing".to_owned()
            } else {
                caps.iter()
                    .map(|c| c.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        };
        let tools = match &self.tools {
            None => "tools as the user set them".to_owned(),
            Some(tools) if tools.is_empty() => "no tools named".to_owned(),
            Some(tools) => format!(
                "tools named for it (each still needs its capabilities): {}",
                tools
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        // The gateway allows a helper only what its ancestors hold now.
        let lapsed = if self.capabilities.is_subset(&self.held) {
            ""
        } else {
            " It uses only what its parent also holds."
        };
        format!(
            "Given {}; its parent holds {} now; {tools}.{lapsed}",
            list(&self.capabilities),
            list(&self.held)
        )
    }
}

/// The subagents delegated from `parent`, shown at `level`. `seen` holds the
/// branch's ancestors, so a cycle in malformed parent links ends instead of
/// recursing.
fn branch(snapshot: &Snapshot, parent: Uuid, level: usize, seen: &BTreeSet<Uuid>) -> Vec<Node> {
    let held = holds(snapshot, parent);
    delegated(snapshot, parent, seen)
        .map(|thread| {
            let mut seen = seen.clone();
            seen.insert(thread.id);
            // Children already shown above (a malformed cycle) are not "more".
            let has_below = delegated(snapshot, thread.id, &seen).next().is_some();
            let more = has_below && level >= LEVELS;
            Node {
                id: thread.id,
                title: thread.title.clone(),
                state: thread.state.clone(),
                mode: thread.mode,
                works_as: thread.works_as.as_ref().map(|a| a.name.clone()),
                given: Grant::of(thread, held.clone()),
                below: if has_below && !more {
                    branch(snapshot, thread.id, level + 1, &seen)
                } else {
                    Vec::new()
                },
                more,
            }
        })
        .collect()
}

/// The conversations delegated from `parent`, other than those in `seen`.
/// What conversation `id` may use now, as the gateway decides it: its grant
/// within its mode's ceiling, intersected with every ancestor's, so a grant
/// an ancestor lost since is lost below it too. Nothing for a conversation
/// the snapshot no longer has.
fn holds(snapshot: &Snapshot, id: Uuid) -> BTreeSet<Capability> {
    let own = |t: &Thread| -> BTreeSet<Capability> {
        let ceiling = t.mode.ceiling();
        t.grant
            .capabilities
            .iter()
            .filter(|c| ceiling.contains(c))
            .copied()
            .collect()
    };
    let Some(thread) = snapshot.thread(id) else {
        return BTreeSet::new();
    };
    let mut held = own(thread);
    let mut seen = BTreeSet::from([id]);
    let mut next = thread.parent;
    // A malformed cycle in parent links ends at the first repeat.
    while let Some(parent) = next.filter(|p| seen.insert(*p)) {
        let Some(ancestor) = snapshot.thread(parent) else {
            break;
        };
        held = held.intersection(&own(ancestor)).copied().collect();
        next = ancestor.parent;
    }
    held
}

fn delegated<'a>(
    snapshot: &'a Snapshot,
    parent: Uuid,
    seen: &'a BTreeSet<Uuid>,
) -> impl Iterator<Item = &'a Thread> + 'a {
    snapshot
        .threads
        .iter()
        .filter(move |t| t.parent == Some(parent) && !seen.contains(&t.id))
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
        let below = branch(&snapshot, thread, 1, &BTreeSet::from([thread]));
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
fn Branch(nodes: Vec<Node>) -> Element {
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
fn Grants(nodes: Vec<Node>) -> Element {
    rsx! {
        for node in nodes {
            Text { key: "{node.id}", strong { "{node.title}" } ": {node.given.line()}" }
            Grants { nodes: node.below.clone() }
        }
    }
}

mod card;
pub(crate) use card::HelperCard;

#[cfg(test)]
mod tests;
