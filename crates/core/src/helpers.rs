//! A conversation's helpers: the conversations started from it, each with
//! what it was given beside what its parent holds (RUN-057), and what the
//! user may give the next one.
use crate::agents::ThreadAgent;
use crate::profiles::AgentProfile;
use crate::{Capability, Id, Mode, ModelKey, ProviderConfig, RunState, Snapshot, Thread};
use std::collections::BTreeSet;

/// Levels nested in one view. Deeper helpers are not dropped: the last level
/// shown says it has more, and opening it shows the next levels.
const LEVELS: usize = 6;

/// A helper as the tree shows it: its state, and the helpers below it down to
/// the last level one view shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Helper {
    pub id: Id,
    pub title: String,
    pub state: RunState,
    pub mode: Mode,
    /// The agent it works as, by name, for an agent's helper.
    pub works_as: Option<String>,
    /// What it was given and what its parent holds.
    pub given: Given,
    pub below: Vec<Helper>,
    /// It has helpers deeper than one view shows; opening it shows them.
    pub more: bool,
}

/// A helper's capabilities and named tools beside its parent's.
#[derive(Debug, Clone, PartialEq)]
pub struct Given {
    capabilities: BTreeSet<Capability>,
    held: BTreeSet<Capability>,
    /// The tools its delegator named; `None` when the user started it.
    tools: Option<BTreeSet<String>>,
}

impl Given {
    /// What it was given beside what its parent holds, a line for each part
    /// there is. A tool that was named is only a request: the gateway denies
    /// one whose capabilities the helper lacks.
    pub fn lines(&self) -> Vec<String> {
        let (given, held) = (&self.capabilities, &self.held);
        let part = |named: &str, some: BTreeSet<Capability>| {
            let labels: Vec<_> = some.iter().map(|c| c.label()).collect();
            // Some labels have commas of their own.
            (!labels.is_empty()).then(|| format!("{named}: {}", labels.join(" · ")))
        };
        // The gateway allows a helper only what its ancestors hold now.
        let uses = part("May use", given & held);
        let tools = self.tools.as_ref().map(|tools| {
            let names: Vec<_> = tools.iter().map(String::as_str).collect();
            if names.is_empty() {
                "Tools named for it: none".to_owned()
            } else {
                format!("Tools named for it: {}", names.join(", "))
            }
        });
        [
            Some(uses.unwrap_or_else(|| "May use: nothing".to_owned())),
            part("Not given", held - given),
            part("Given, but its parent no longer has it", given - held),
            tools,
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// The helpers of conversation `id`, each with its own.
pub fn tree(snapshot: &Snapshot, id: Id) -> Vec<Helper> {
    branch(snapshot, id, 1, &BTreeSet::from([id]))
}

/// The helpers of `parent`, shown at `level`. `seen` holds the branch's
/// ancestors, so a cycle in malformed parent links ends instead of recursing.
fn branch(snapshot: &Snapshot, parent: Id, level: usize, seen: &BTreeSet<Id>) -> Vec<Helper> {
    let held = holds(snapshot, parent);
    helpers(snapshot, parent, seen)
        .map(|thread| {
            let mut seen = seen.clone();
            seen.insert(thread.id);
            // Those already shown above (a malformed cycle) are not "more".
            let has_below = helpers(snapshot, thread.id, &seen).next().is_some();
            let more = has_below && level >= LEVELS;
            Helper {
                id: thread.id,
                title: thread.title.clone(),
                state: thread.state.clone(),
                mode: thread.mode,
                works_as: thread.works_as.as_ref().map(|a| a.name.clone()),
                given: Given {
                    capabilities: thread.grant.capabilities.clone(),
                    held: held.clone(),
                    tools: thread.named_tools.clone(),
                },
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

/// The conversations started from `parent`, other than those in `seen`.
fn helpers<'a>(
    snapshot: &'a Snapshot,
    parent: Id,
    seen: &'a BTreeSet<Id>,
) -> impl Iterator<Item = &'a Thread> + 'a {
    let threads = snapshot.threads.iter();
    threads.filter(move |t| t.parent == Some(parent) && !seen.contains(&t.id))
}

/// Conversation `id` and those it was started from, nearest first. A
/// malformed cycle in parent links ends at the first repeat.
fn line_of(snapshot: &Snapshot, id: Id) -> impl Iterator<Item = &Thread> {
    let mut seen = BTreeSet::new();
    std::iter::successors(snapshot.thread(id), move |thread| {
        seen.insert(thread.id);
        let parent = thread.parent.filter(|parent| !seen.contains(parent))?;
        snapshot.thread(parent)
    })
}

/// What conversation `id` may use now, as the gateway decides it: its grant
/// within its mode's ceiling, intersected with every ancestor's, so a grant
/// an ancestor lost since is lost below it too. Nothing for a conversation
/// the snapshot no longer has.
pub fn holds(snapshot: &Snapshot, id: Id) -> BTreeSet<Capability> {
    let own = |thread: &Thread| {
        let ceiling = thread.mode.ceiling();
        &thread.grant.capabilities & &ceiling
    };
    line_of(snapshot, id)
        .map(own)
        .reduce(|held, above| &held & &above)
        .unwrap_or_default()
}

/// The agent whose work conversation `id` is part of: its own, or that of the
/// nearest conversation it was started from. Its helpers work as that agent,
/// or as one it hands tickets to (RUN-050, RUN-053).
pub fn carrier(snapshot: &Snapshot, id: Id) -> Option<&ThreadAgent> {
    line_of(snapshot, id)
        .find_map(|thread| thread.agent.as_deref())
        .filter(|agent| !agent.deleted)
}

/// The one model a helper started from `profile` uses, of those that are
/// `listed`: one the conversation already `allowed` its helpers if there is
/// one. `None` if the profile names a model that no connection or several
/// have, so the gateway could not tell which is meant.
pub fn model_of<'a>(
    profile: &AgentProfile,
    allowed: &'a BTreeSet<ModelKey>,
    listed: impl IntoIterator<Item = &'a ModelKey>,
    providers: &[ProviderConfig],
) -> Option<ModelKey> {
    let mut matching = allowed.iter().filter(|key| profile.names(key, providers));
    if let Some(key) = matching.next() {
        return matching.next().is_none().then(|| key.clone());
    }
    let mut listed = listed.into_iter();
    let key = listed.by_ref().find(|key| profile.names(key, providers))?;
    let other = listed.any(|other| other != key && profile.names(other, providers));
    (!other).then(|| key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(parent: Option<&Thread>) -> Thread {
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Code);
        thread.parent = parent.map(|parent| parent.id);
        thread
    }

    fn agent() -> Box<ThreadAgent> {
        Box::new(ThreadAgent {
            id: Id::new_v4().simple().to_string(),
            name: Id::new_v4().to_string(),
            digest: String::new(),
            role: String::new(),
            personality: None,
            instructions: String::new(),
            skills: vec![],
            deleted: false,
        })
    }

    #[test]
    fn a_helper_belongs_to_the_nearest_agent_above_it() {
        let mut first = thread(None);
        first.agent = Some(agent());
        let helper = thread(Some(&first));
        let below = thread(Some(&helper));
        let alone = thread(None);
        let mut snapshot = Snapshot {
            threads: vec![first.clone(), helper, below.clone(), alone.clone()],
            ..Snapshot::default()
        };
        let carries = |snapshot: &Snapshot, id| carrier(snapshot, id).map(|agent| agent.id.clone());
        let agent = first.agent.as_ref().map(|agent| agent.id.clone());
        assert_eq!(carries(&snapshot, below.id), agent);
        assert_eq!(carries(&snapshot, alone.id), None);
        // A deleted agent starts nothing, and a cycle ends.
        if let Some(agent) = &mut snapshot.threads[0].agent {
            agent.deleted = true;
        }
        snapshot.threads[0].parent = Some(below.id);
        assert_eq!(carries(&snapshot, below.id), None);
    }

    #[test]
    fn a_profile_names_one_model_or_none() {
        let key = |model: &str| ModelKey {
            provider: Id::new_v4(),
            model: model.to_owned(),
        };
        let name = Id::new_v4().to_string();
        let (one, other, twin) = (key(&name), key(&Id::new_v4().to_string()), key(&name));
        let mut profile = AgentProfile {
            id: Id::new_v4().simple().to_string(),
            name: String::new(),
            description: None,
            mode: None,
            model: Some(name),
            connection: None,
            capabilities: None,
            instructions: String::new(),
            digest: String::new(),
        };
        let of = |profile: &AgentProfile, allowed: &[&ModelKey], listed: &[&ModelKey]| {
            let allowed = allowed.iter().map(|key| (*key).clone()).collect();
            model_of(profile, &allowed, listed.iter().copied(), &[])
        };
        assert_eq!(of(&profile, &[], &[&other, &one]), Some(one.clone()));
        assert_eq!(of(&profile, &[], &[&other]), None);
        // Two connections have it: only what is allowed tells them apart.
        assert_eq!(of(&profile, &[], &[&one, &twin]), None);
        assert_eq!(of(&profile, &[&twin], &[&one, &twin]), Some(twin.clone()));
        assert_eq!(of(&profile, &[&one, &twin], &[&one]), None);
        profile.model = None;
        assert_eq!(of(&profile, &[&other], &[&one]), Some(other.clone()));
    }
}
