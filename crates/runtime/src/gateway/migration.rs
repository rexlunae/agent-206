//! Moving agent profiles, teams and conversations without an agent over to
//! agents (AGT-080 – AGT-083).
//!
//! [`plan`] computes, from the profiles, teams, agents and conversations as
//! they are, what the migration would do; the user reviews that plan and
//! applies it by its digest, so only what was reviewed is applied. Applying
//! keeps the profile and team files; the user removes them by confirming
//! afterwards (AGT-083).
//!
//! Conversations of one project and mode that held the same authority
//! (capabilities, tool settings and run budget) share one migration agent
//! staffed with exactly that authority, so no conversation can do anything
//! after that it could not do before, and loses nothing (AGT-082).
//! Conversations outside any project stay without an agent, and the plan
//! says so.
use super::{Gateway, GatewayError, Result, check, staffing::MAX_PER_PROJECT};
use a206_core::{
    AgentDraft, AgentModel, AgentProfiles, AgentTeams, Agents, EventKind, Function, Id, Mode,
    Snapshot, Staffing, Thread, ToolBudget, ToolPermission,
    agents::ThreadAgent,
    migration::{
        AgentSource, KeptBecause, MigrationNote, MigrationPlan, OldFile, OldFileKind, PlannedAgent,
        PlannedConversation,
    },
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// The suffix of the marker beside a migrated profile or team file,
/// holding the digest the file had when it was migrated.
const MIGRATED: &str = "migrated";

/// The suffix of the marker beside a team file whose agents a migration
/// started writing, holding the team file's digest.
const MIGRATING: &str = "migrating";

/// Drop every agent of a team one of whose agents is dropped: a team is
/// migrated whole or not at all, since its routes and shared instructions
/// live in its agents and its file is removed once they are written.
fn incomplete_teams(
    teams: &AgentTeams,
    agents: &[PlannedAgent],
    dropped: &mut Vec<String>,
    notes: &mut Vec<MigrationNote>,
) {
    loop {
        let mut more = false;
        for team in &teams.teams {
            let of_team: Vec<&str> = agents
                .iter()
                .filter(|a| match &a.source {
                    AgentSource::Profile {
                        coordinates,
                        member_of,
                        ..
                    } => coordinates.contains(&team.id) || member_of.contains(&team.id),
                    AgentSource::Conversations { .. } => false,
                })
                .map(|a| a.draft.id.as_str())
                .collect();
            if !of_team.iter().any(|id| dropped.iter().any(|d| d == id)) {
                continue;
            }
            for id in of_team {
                if !dropped.iter().any(|d| d == id) {
                    dropped.push(id.to_owned());
                    notes.push(MigrationNote::TeamIncomplete {
                        team: team.id.clone(),
                        agent: id.to_owned(),
                    });
                    more = true;
                }
            }
        }
        if !more {
            return;
        }
    }
}

/// The teams `agent` coordinates or belongs to.
fn teams_of(agent: &PlannedAgent) -> Vec<&String> {
    match &agent.source {
        AgentSource::Profile {
            coordinates,
            member_of,
            ..
        } => coordinates.iter().chain(member_of).collect(),
        AgentSource::Conversations { .. } => vec![],
    }
}

/// What the gateway can take: how many more agents, and whether a draft
/// is a valid agent (the reason it is not, for the user).
pub(super) struct Room<F, E> {
    pub agents: usize,
    pub check: F,
    /// Whether an agent with this ID exists now.
    pub exists: E,
}

/// What a conversation could do: the authority its migration agent and
/// that agent's staffing must give it exactly. It names no project: one
/// agent carries the conversations of every project that held the same
/// authority, staffed on each (AGT-082).
#[derive(PartialEq)]
struct Authority<'a> {
    mode: Mode,
    capabilities: &'a BTreeSet<a206_core::Capability>,
    tool_permissions: &'a BTreeMap<String, ToolPermission>,
    budget: ToolBudget,
}

/// The plan for `state` as it stands, with the profiles, teams and agents
/// read now. `taken` says whether an agent ID is in use or retired;
/// `migrated` whether a file with that digest was migrated already.
pub(super) fn plan(
    state: &Snapshot,
    profiles: &AgentProfiles,
    teams: &AgentTeams,
    taken: impl Fn(&str) -> bool,
    migrated: impl Fn(OldFileKind, &str, &str) -> bool,
    gateway: Room<impl Fn(&AgentDraft) -> std::result::Result<(), String>, impl Fn(&str) -> bool>,
) -> MigrationPlan {
    let mut notes = vec![];
    let mut old_files = vec![];
    for problem in profiles.problems.iter().chain(&teams.problems) {
        notes.push(MigrationNote::Unreadable {
            file: problem.file.clone(),
            reason: problem.error.message.clone(),
        });
    }
    let mut agents: Vec<PlannedAgent> = vec![];
    for profile in &profiles.profiles {
        if migrated(OldFileKind::Profile, &profile.id, &profile.digest) {
            old_files.push(OldFile {
                kind: OldFileKind::Profile,
                id: profile.id.clone(),
                digest: profile.digest.clone(),
            });
            continue;
        }
        if taken(&profile.id) {
            notes.push(MigrationNote::IdTaken {
                profile: profile.id.clone(),
            });
            continue;
        }
        let function = match profile.mode {
            Some(mode) => function_of(mode),
            None => {
                notes.push(MigrationNote::NoMode {
                    profile: profile.id.clone(),
                });
                Function::Chat
            }
        };
        agents.push(PlannedAgent {
            draft: AgentDraft {
                id: profile.id.clone(),
                name: profile.name.clone(),
                role: profile
                    .description
                    .clone()
                    .filter(|d| !d.trim().is_empty())
                    .unwrap_or_else(|| profile.name.clone()),
                personality: None,
                function,
                instructions: profile.instructions.clone(),
                model: profile.model.clone().map(|model| AgentModel {
                    model,
                    connection: profile.connection.clone(),
                }),
                helper_models: vec![],
                capabilities: profile.capabilities.clone(),
                // A profile granted nothing itself: its subagents held
                // what their parent passed on. The user grants it.
                everywhere: BTreeSet::new(),
                tool_permissions: Default::default(),
                routes: vec![],
                reviewers: vec![],
                skills: vec![],
                max_active: 1,
                effort: None,
                accepts_from: vec![],
                avatar: None,
                disabled: false,
            },
            source: AgentSource::Profile {
                profile: profile.id.clone(),
                coordinates: vec![],
                member_of: vec![],
            },
        });
    }
    // A team becomes its coordinator's agent, managing and routing to the
    // members; the team's instructions go to each of them (AGT-081).
    for team in &teams.teams {
        if migrated(OldFileKind::Team, &team.id, &team.digest) {
            old_files.push(OldFile {
                kind: OldFileKind::Team,
                id: team.id.clone(),
                digest: team.digest.clone(),
            });
            continue;
        }
        let heading = (!team.instructions.trim().is_empty())
            .then(|| format!("\n\n# Team {}\n\n{}", team.name, team.instructions.trim()));
        let mut routes = vec![];
        for member in &team.members {
            match agents.iter_mut().find(|a| &a.draft.id == member) {
                Some(agent) => {
                    if let Some(heading) = &heading {
                        agent.draft.instructions.push_str(heading);
                    }
                    if let AgentSource::Profile { member_of, .. } = &mut agent.source {
                        member_of.push(team.id.clone());
                    }
                    routes.push(member.clone());
                }
                None => notes.push(MigrationNote::MissingMember {
                    team: team.id.clone(),
                    member: member.clone(),
                }),
            }
        }
        let Some(coordinator) = agents.iter_mut().find(|a| a.draft.id == team.coordinator) else {
            notes.push(MigrationNote::MissingMember {
                team: team.id.clone(),
                member: team.coordinator.clone(),
            });
            continue;
        };
        coordinator.draft.function = Function::Manage;
        for route in routes {
            if route != coordinator.draft.id && !coordinator.draft.routes.contains(&route) {
                coordinator.draft.routes.push(route);
            }
        }
        if let Some(heading) = &heading {
            coordinator.draft.instructions.push_str(heading);
        }
        if let AgentSource::Profile { coordinates, .. } = &mut coordinator.source {
            coordinates.push(team.id.clone());
        }
    }
    // Conversations: one migration agent for each mode and authority in
    // use, staffed on every project whose conversations held it (AGT-082).
    // Permissions tie to a project only where they act on it: what acts
    // beyond the project goes on the agent, the rest on its staffing.
    let mut groups: Vec<(Authority<'_>, Vec<(Id, &Thread)>)> = vec![];
    for thread in state
        .threads
        .iter()
        .filter(|t| t.parent.is_none() && t.agent.is_none())
    {
        // A conversation of a project since removed counts as outside any.
        let Some(project) = thread
            .project
            .filter(|p| state.projects.iter().any(|known| known.id == *p))
        else {
            notes.push(MigrationNote::NoProject {
                conversation: thread.id,
                title: thread.title.clone(),
            });
            continue;
        };
        let authority = Authority {
            mode: thread.mode,
            capabilities: &thread.grant.capabilities,
            tool_permissions: &thread.tool_permissions,
            budget: thread.tool_budget,
        };
        match groups.iter_mut().find(|(a, _)| *a == authority) {
            Some((_, threads)) => threads.push((project, thread)),
            None => groups.push((authority, vec![(project, thread)])),
        }
    }
    let mut staffing: Vec<Staffing> = vec![];
    let mut conversations = vec![];
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for (authority, threads) in groups {
        // The projects it is staffed on, in the order first met; a project
        // already holding the most agents it may keeps its conversations
        // without an agent.
        let mut projects: Vec<Id> = vec![];
        let mut kept: Vec<(Id, &Thread)> = vec![];
        for (project, thread) in threads {
            if !projects.contains(&project) {
                let staffed = state
                    .staffing
                    .iter()
                    .filter(|s| s.project == project)
                    .count()
                    + staffing.iter().filter(|s| s.project == project).count();
                if staffed >= MAX_PER_PROJECT {
                    match notes.iter_mut().find(|n| {
                        matches!(n, MigrationNote::ProjectFull { project: p, .. } if *p == project)
                    }) {
                        Some(MigrationNote::ProjectFull { conversations, .. }) => *conversations += 1,
                        _ => notes.push(MigrationNote::ProjectFull {
                            project,
                            conversations: 1,
                        }),
                    }
                    continue;
                }
                projects.push(project);
            }
            kept.push((project, thread));
        }
        if projects.is_empty() {
            continue;
        }
        let n = count.entry(authority.mode.label()).or_default();
        *n += 1;
        let base = authority.mode.label().to_lowercase();
        // At most as many tries as the gateway holds agents, plus this
        // plan's: past that every ID reads as taken (an unreadable agents
        // directory), and the group stays without an agent.
        let tries = a206_core::agents::MAX_AGENTS + agents.len() + *n;
        let free = (*n..=tries).find_map(|nth| {
            let id = match nth {
                1 => base.clone(),
                n => format!("{base}-{n}"),
            };
            (!taken(&id) && !agents.iter().any(|a| a.draft.id == id)).then_some(id)
        });
        let Some(id) = free else {
            notes.push(MigrationNote::NoRoom { agent: base });
            continue;
        };
        let function = function_of(authority.mode);
        let name = match *n {
            1 => authority.mode.label().to_owned(),
            n => format!("{} {n}", authority.mode.label()),
        };
        let ceiling = function.ceiling();
        let held = |toward: bool| -> BTreeSet<a206_core::Capability> {
            authority
                .capabilities
                .iter()
                .filter(|c| c.toward_project() == toward && ceiling.contains(c))
                .copied()
                .collect()
        };
        // Tools set under an old name are set under the new one.
        let renamed = {
            let mut permissions = authority.tool_permissions.clone();
            a206_core::tools::rename_sent_tools(&mut permissions);
            permissions
        };
        agents.push(PlannedAgent {
            draft: AgentDraft {
                id: id.clone(),
                name,
                role: format!(
                    "Carries the {} conversations that were started before agents",
                    authority.mode.label()
                ),
                personality: None,
                function,
                instructions: String::new(),
                model: None,
                helper_models: vec![],
                capabilities: None,
                everywhere: held(false),
                // Each side counts only for its own tools (AGT-034): the
                // agent for tools beyond a project, the staffing for the rest.
                tool_permissions: renamed.clone(),
                routes: vec![],
                reviewers: vec![],
                skills: vec![],
                max_active: 1,
                effort: None,
                accepts_from: vec![],
                avatar: None,
                disabled: false,
            },
            source: AgentSource::Conversations {
                projects: projects.clone(),
                mode: authority.mode,
            },
        });
        for project in projects {
            staffing.push(Staffing {
                agent: id.clone(),
                project,
                capabilities: held(true),
                tool_permissions: renamed.clone(),
                budget: authority.budget,
                daily_tokens: None,
                // Set below: a project's first staffing is its default.
                default: false,
            });
        }
        conversations.extend(kept.into_iter().map(|(_, t)| PlannedConversation {
            conversation: t.id,
            title: t.title.clone(),
            agent: id.clone(),
        }));
    }
    // Every agent as it will be written: capabilities within its final
    // function, valid as a whole, and room for it, so applying cannot fail
    // half way on a draft.
    let mut dropped = vec![];
    for planned in &mut agents {
        let draft = &mut planned.draft;
        if let Some(capabilities) = &mut draft.capabilities {
            let ceiling = draft.function.ceiling();
            let above: Vec<_> = capabilities.difference(&ceiling).copied().collect();
            if !above.is_empty() {
                capabilities.retain(|c| ceiling.contains(c));
                notes.push(MigrationNote::Narrowed {
                    agent: draft.id.clone(),
                    dropped: above,
                });
            }
        }
        if let Err(reason) = (gateway.check)(draft) {
            notes.push(MigrationNote::Invalid {
                agent: draft.id.clone(),
                reason,
            });
            dropped.push(draft.id.clone());
        }
    }
    incomplete_teams(teams, &agents, &mut dropped, &mut notes);
    // Room is given to whole teams: a team that does not fit takes none,
    // and agents after it may still fit.
    let mut room = gateway.agents;
    let mut placed: Vec<&str> = vec![];
    for planned in &agents {
        let id = planned.draft.id.as_str();
        if dropped.iter().any(|d| d == id) || placed.contains(&id) {
            continue;
        }
        // Every agent joined to this one through teams, transitively.
        let mut group = vec![planned];
        let mut grow = true;
        while grow {
            grow = false;
            for other in &agents {
                if group.iter().any(|g| g.draft.id == other.draft.id) {
                    continue;
                }
                let joined = teams_of(other)
                    .iter()
                    .any(|t| group.iter().any(|g| teams_of(g).contains(t)));
                if joined {
                    group.push(other);
                    grow = true;
                }
            }
        }
        if group.len() <= room {
            room -= group.len();
            placed.extend(group.iter().map(|g| g.draft.id.as_str()));
        } else {
            for member in group {
                notes.push(MigrationNote::NoRoom {
                    agent: member.draft.id.clone(),
                });
                dropped.push(member.draft.id.clone());
            }
        }
    }
    agents.retain(|a| !dropped.contains(&a.draft.id));
    for planned in &mut agents {
        planned.draft.routes.retain(|r| !dropped.contains(r));
    }
    staffing.retain(|s| !dropped.contains(&s.agent));
    conversations.retain(|c| !dropped.contains(&c.agent));
    // A project's first staffing is its default (AGT-032).
    let mut seen = BTreeSet::new();
    for record in &mut staffing {
        record.default = seen.insert(record.project)
            && !state.staffing.iter().any(|s| s.project == record.project);
    }
    // An old file is offered for removal only while the agent it became
    // exists and no unstarted work item still reads it.
    let mut needs: BTreeMap<(OldFileKind, &str), usize> = BTreeMap::new();
    for item in state.work_items.iter().filter(|i| {
        i.thread.is_none()
            && !matches!(
                i.status,
                a206_core::operations::WorkStatus::Done
                    | a206_core::operations::WorkStatus::Cancelled
            )
    }) {
        match &item.assignee {
            Some(a206_core::operations::WorkAssignee::Profile(id)) => {
                *needs
                    .entry((OldFileKind::Profile, id.as_str()))
                    .or_default() += 1;
            }
            Some(a206_core::operations::WorkAssignee::Team(id)) => {
                *needs.entry((OldFileKind::Team, id.as_str())).or_default() += 1;
                // Starting a team's work reads its coordinator's and
                // members' profiles too.
                if let Some(team) = teams.get(id) {
                    for profile in std::iter::once(&team.coordinator).chain(&team.members) {
                        *needs
                            .entry((OldFileKind::Profile, profile.as_str()))
                            .or_default() += 1;
                    }
                }
            }
            None => {}
        }
    }
    let mut keep = |file: &OldFile, why: Option<KeptBecause>| match why {
        Some(why) => {
            notes.push(MigrationNote::Kept {
                kind: file.kind,
                id: file.id.clone(),
                why,
            });
            false
        }
        None => true,
    };
    // Teams first: a team that stays keeps the profiles it reads.
    old_files.retain(|file| {
        if file.kind != OldFileKind::Team {
            return true;
        }
        let coordinator = teams.get(&file.id).map(|t| t.coordinator.as_str());
        let why = if !coordinator.is_some_and(|a| (gateway.exists)(a)) {
            Some(KeptBecause::AgentMissing)
        } else {
            needs
                .get(&(file.kind, file.id.as_str()))
                .map(|count| KeptBecause::WorkItems { count: *count })
        };
        keep(file, why)
    });
    let staying: Vec<&a206_core::AgentTeam> = teams
        .teams
        .iter()
        .filter(|t| {
            !old_files
                .iter()
                .any(|f| f.kind == OldFileKind::Team && f.id == t.id)
        })
        .collect();
    old_files.retain(|file| {
        if file.kind != OldFileKind::Profile {
            return true;
        }
        let why = if !(gateway.exists)(&file.id) {
            Some(KeptBecause::AgentMissing)
        } else if let Some(count) = needs.get(&(file.kind, file.id.as_str())) {
            Some(KeptBecause::WorkItems { count: *count })
        } else {
            staying
                .iter()
                .find(|t| t.coordinator == file.id || t.members.contains(&file.id))
                .map(|t| KeptBecause::Team { team: t.id.clone() })
        };
        keep(file, why)
    });
    let mut plan = MigrationPlan {
        digest: String::new(),
        agents,
        staffing,
        conversations,
        notes,
        old_files,
    };
    plan.digest = digest(&plan);
    plan
}

/// The function a mode's conversations carry over to.
fn function_of(mode: Mode) -> Function {
    match mode {
        Mode::Chat => Function::Chat,
        Mode::Plan => Function::Plan,
        Mode::Code => Function::Code,
        Mode::Review => Function::Review,
        Mode::Research => Function::Research,
        Mode::Operate => Function::Operate,
        Mode::Manage => Function::Manage,
    }
}

/// SHA-256 of the plan without its digest.
fn digest(plan: &MigrationPlan) -> String {
    let mut hasher = Sha256::new();
    let body = (
        &plan.agents,
        &plan.staffing,
        &plan.conversations,
        &plan.notes,
        &plan.old_files,
    );
    // Encoding plain data into memory cannot fail.
    if let Ok(bytes) = rmp_serde::to_vec(&body) {
        hasher.update(bytes);
    }
    crate::instructions::hex(&hasher.finalize())
}

/// The directory of `kind`'s files under the state directory `root`.
fn directory(root: &std::path::Path, kind: OldFileKind) -> std::path::PathBuf {
    root.join(match kind {
        OldFileKind::Profile => a206_core::profiles::DIRECTORY,
        OldFileKind::Team => a206_core::teams::DIRECTORY,
    })
}

impl Gateway {
    /// The migration as it would be applied now.
    pub(super) fn migration_plan(&self) -> Result<MigrationPlan> {
        let store = self.lock()?;
        Ok(plan_under(&store)?.0)
    }

    /// Apply the plan named by `digest`, if it is still the plan for the
    /// state as it stands (AGT-083): create its agents, add its staffing and
    /// attach its conversations, keeping the profile and team files.
    pub(super) fn apply_migration(&self, digest: &str) -> Result<MigrationPlan> {
        let mut store = self.lock()?;
        let (plan, teams) = plan_under(&store)?;
        check(
            plan.digest == digest,
            GatewayError::Conflict(
                "the profiles, teams or conversations changed since this migration was reviewed; review it again",
            ),
        )?;
        check(
            !plan.is_empty(),
            GatewayError::Invalid("there is nothing to migrate"),
        )?;
        let root = store.root.clone();
        let agents_dir = root.join(a206_core::agents::DIRECTORY);
        let teams_dir = directory(&root, OldFileKind::Team);
        let migrating: Vec<&a206_core::AgentTeam> = teams
            .teams
            .iter()
            .filter(|t| {
                plan.agents.iter().any(|a| {
                    matches!(&a.source, AgentSource::Profile { coordinates, .. }
                        if coordinates.contains(&t.id))
                })
            })
            .collect();
        // A team is marked as being migrated first, so if apply stops once
        // all its profiles are written, a fresh plan still finishes it.
        for team in &migrating {
            crate::agent_profiles::set_mark(&teams_dir, &team.id, MIGRATING, Some(&team.digest))?;
        }
        // Agents first: a conversation is attached only to one that exists.
        // Each profile is marked as soon as its agent is written, so if a
        // later step fails, a fresh plan lists it as migrated rather than as
        // an ID collision.
        for planned in &plan.agents {
            crate::agents::save(&agents_dir, planned.draft.clone(), None)?;
            mark_profile(&root, &planned.source)?;
        }
        // A team only once all its agents are written.
        for team in &migrating {
            crate::agent_profiles::set_mark(&teams_dir, &team.id, MIGRATED, Some(&team.digest))?;
            crate::agent_profiles::set_mark(&teams_dir, &team.id, MIGRATING, None)?;
        }
        let mut events = vec![];
        for staffing in &plan.staffing {
            store.state.staffing.push(staffing.clone());
            events.push(EventKind::ProjectChanged {
                id: staffing.project,
            });
        }
        for planned in &plan.conversations {
            let agent = crate::agents::find(&agents_dir, &planned.agent)?;
            let thread = store.thread_mut(planned.conversation)?;
            // Its authority is its staffing's, which is what it held.
            thread.agent = Some(Box::new(ThreadAgent::from(&agent)));
            // The agent's tool settings beyond the project bind it at once,
            // as far as they tighten; the rest wait for its next run.
            thread.agent_tool_permissions = super::staffing::tighten(
                &thread.agent_tool_permissions,
                &agent.definition.tool_permissions,
            );
            events.push(EventKind::ThreadChanged {
                id: planned.conversation,
            });
        }
        store.persist_all(events)?;
        let applied = plan_under(&store)?.0;
        drop(store);
        self.policy_changed();
        Ok(applied)
    }

    /// Remove the migrated profile and team files once the user confirms
    /// them, by the digest of the plan that listed them (AGT-083). A file
    /// changed since it was migrated is not listed, so it stays.
    pub(super) fn confirm_migration(&self, digest: &str) -> Result<MigrationPlan> {
        let store = self.lock()?;
        let (plan, _) = plan_under(&store)?;
        check(
            plan.digest == digest,
            GatewayError::Conflict(
                "the profiles, teams or conversations changed since this migration was reviewed; review it again",
            ),
        )?;
        check(
            !plan.old_files.is_empty(),
            GatewayError::Invalid("no migrated profile or team files wait for removal"),
        )?;
        for file in &plan.old_files {
            let dir = directory(&store.root, file.kind);
            crate::agent_profiles::remove_file(
                &dir,
                &file.id,
                &file.digest,
                a206_core::profiles::MAX_FILE,
            )?;
            crate::agent_profiles::set_mark(&dir, &file.id, MIGRATED, None)?;
            if file.kind == OldFileKind::Team {
                crate::agent_profiles::set_mark(&dir, &file.id, MIGRATING, None)?;
            }
        }
        Ok(plan_under(&store)?.0)
    }
}

/// Mark the profile `source` names as migrated with the digest it has.
fn mark_profile(root: &std::path::Path, source: &AgentSource) -> Result<()> {
    let AgentSource::Profile { profile, .. } = source else {
        return Ok(());
    };
    let profiles = directory(root, OldFileKind::Profile);
    let file = crate::agent_profiles::find(&profiles, profile)?;
    crate::agent_profiles::set_mark(&profiles, profile, MIGRATED, Some(&file.digest))?;
    Ok(())
}

/// The plan under the state lock `store`, with the teams it read.
fn plan_under(store: &crate::store::Store) -> Result<(MigrationPlan, AgentTeams)> {
    let root = &store.root;
    let profiles = crate::agent_profiles::load(&directory(root, OldFileKind::Profile))?;
    let teams = crate::agent_teams::load(&directory(root, OldFileKind::Team))?;
    let agents_dir = root.join(a206_core::agents::DIRECTORY);
    let agents: Agents = crate::agents::load(&agents_dir)?;
    // Lookups inside the agents directory must work: an error here fails
    // the plan, rather than making every ID read as taken.
    crate::agents::retired(&agents_dir, "migration-probe")?;
    let mut marks = BTreeMap::new();
    for profile in &profiles.profiles {
        let dir = directory(root, OldFileKind::Profile);
        if let Some(mark) = crate::agent_profiles::mark(&dir, &profile.id, MIGRATED)? {
            marks.insert((OldFileKind::Profile, profile.id.clone()), mark);
        }
    }
    for team in &teams.teams {
        let dir = directory(root, OldFileKind::Team);
        if let Some(mark) = crate::agent_profiles::mark(&dir, &team.id, MIGRATED)? {
            marks.insert((OldFileKind::Team, team.id.clone()), mark);
            continue;
        }
        // A migration that stopped after writing all of a team's agents:
        // the team as it was then, and each of its profiles migrated
        // unchanged, finish it.
        let started = crate::agent_profiles::mark(&dir, &team.id, MIGRATING)?;
        let done = |id: &String| {
            profiles
                .get(id)
                .is_none_or(|p| marks.get(&(OldFileKind::Profile, id.clone())) == Some(&p.digest))
        };
        if started.as_ref() == Some(&team.digest)
            && profiles.get(&team.coordinator).is_some()
            && done(&team.coordinator)
            && team.members.iter().all(done)
        {
            marks.insert((OldFileKind::Team, team.id.clone()), team.digest.clone());
        }
    }
    let taken = |id: &str| {
        agents.get(id).is_some()
            || agents
                .problems
                .iter()
                .any(|p| p.file.trim_end_matches(".toml") == id)
            // A retired ID may still be named in the vault: reusing it
            // needs the user's `vault forget-agent` first. An ID whose mark
            // cannot be read counts as taken.
            || !matches!(crate::agents::retired(&agents_dir, id), Ok(None))
    };
    let migrated = |kind, id: &str, digest: &str| {
        marks
            .get(&(kind, id.to_owned()))
            .is_some_and(|mark| mark == digest)
    };
    let gateway = Room {
        agents: a206_core::agents::MAX_AGENTS
            .saturating_sub(agents.agents.len() + agents.problems.len()),
        check: |draft: &AgentDraft| {
            crate::agents::checked(draft.clone())
                .map(drop)
                .map_err(|error| error.to_string())
        },
        exists: |id: &str| agents.get(id).is_some(),
    };
    let plan = plan(&store.state, &profiles, &teams, taken, migrated, gateway);
    Ok((plan, teams))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{AgentProfile, AgentTeam, Capability, Project};

    fn profile(id: &str, mode: Option<Mode>) -> AgentProfile {
        AgentProfile {
            id: id.into(),
            name: format!("{id} name"),
            description: Some(format!("{id} role")),
            mode,
            model: None,
            connection: None,
            capabilities: Some([Capability::ReadWorkspace].into()),
            instructions: format!("{id} instructions"),
            digest: format!("{id} digest"),
        }
    }

    /// A gateway's empty state with one project, and two of its
    /// conversations of each listed grant.
    fn state(grants: &[(Mode, &[Capability])]) -> (tempfile::TempDir, Snapshot, Id) {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let mut state = gateway.snapshot().unwrap();
        let project = Id::new_v4();
        state.projects.push(Project {
            id: project,
            name: "Books".into(),
            root: "/".into(),
            manager: Id::new_v4(),
        });
        for (mode, capabilities) in grants {
            for _ in 0..2 {
                let mut thread = Thread::new("t".into(), *mode);
                thread.project = Some(project);
                thread.grant.capabilities = capabilities.iter().copied().collect();
                state.threads.push(thread);
            }
        }
        (dir, state, project)
    }

    fn room(
        agents: usize,
    ) -> Room<impl Fn(&AgentDraft) -> std::result::Result<(), String>, impl Fn(&str) -> bool> {
        Room {
            agents,
            check: |draft: &AgentDraft| match draft.id.as_str() {
                "broken" => Err("too long".to_owned()),
                _ => Ok(()),
            },
            exists: |id: &str| id != "gone",
        }
    }

    fn none() -> AgentTeams {
        AgentTeams {
            teams: vec![],
            problems: vec![],
        }
    }

    fn no_profiles() -> AgentProfiles {
        AgentProfiles {
            profiles: vec![],
            problems: vec![],
        }
    }

    #[test]
    fn conversations_that_held_the_same_authority_share_one_agent() {
        let read: &[Capability] = &[Capability::ReadWorkspace];
        let write: &[Capability] = &[Capability::ReadWorkspace, Capability::WriteWorkspace];
        let (_dir, mut state, project) =
            state(&[(Mode::Code, read), (Mode::Code, write), (Mode::Plan, read)]);
        // Not migrated: an agent's own conversation and a helper.
        let mut owned = Thread::new("owned".into(), Mode::Code);
        owned.project = Some(project);
        owned.agent = Some(Box::new(ThreadAgent {
            id: "keeper".into(),
            name: "Keeper".into(),
            digest: String::new(),
            role: String::new(),
            personality: None,
            instructions: String::new(),
            skills: vec![],
            deleted: false,
        }));
        let mut helper = Thread::new("helper".into(), Mode::Code);
        helper.project = Some(project);
        helper.parent = Some(owned.id);
        // Outside any project: stays, and the plan says so.
        let loose = Thread::new("loose".into(), Mode::Chat);
        let loose_id = loose.id;
        state.threads.extend([owned, helper, loose]);

        let plan = plan(
            &state,
            &no_profiles(),
            &none(),
            |_| false,
            |_, _, _| false,
            room(128),
        );
        let ids: Vec<_> = plan.agents.iter().map(|a| a.draft.id.clone()).collect();
        assert_eq!(
            ids,
            ["code".to_owned(), "code-2".to_owned(), "plan".to_owned()]
        );
        let names: Vec<_> = plan.agents.iter().map(|a| a.draft.name.as_str()).collect();
        assert_eq!(names, ["Code", "Code 2", "Plan"]);
        assert_eq!(plan.agents[2].draft.function, Function::Plan);
        // Each agent's staffing is exactly what its conversations held.
        assert_eq!(plan.staffing.len(), 3);
        assert_eq!(
            plan.staffing[1].capabilities,
            write.iter().copied().collect()
        );
        assert_eq!(
            plan.staffing[0].capabilities,
            read.iter().copied().collect()
        );
        // The project's first staffing is its default, and only that one.
        let defaults: Vec<_> = plan.staffing.iter().map(|s| s.default).collect();
        assert_eq!(defaults, [true, false, false]);
        assert_eq!(plan.conversations.len(), 6);
        for (n, agent) in ids.iter().enumerate() {
            let attached = plan
                .conversations
                .iter()
                .filter(|c| &c.agent == agent)
                .count();
            assert_eq!(attached, 2, "agent {n}");
        }
        assert_eq!(
            plan.notes,
            [MigrationNote::NoProject {
                conversation: loose_id,
                title: "loose".into()
            }]
        );

        // An ID in use moves the migration agent to the next free one; a
        // project already staffed keeps its default.
        state.staffing.push(Staffing {
            agent: "keeper".into(),
            project,
            capabilities: BTreeSet::new(),
            tool_permissions: BTreeMap::new(),
            budget: ToolBudget::default(),
            daily_tokens: None,
            default: true,
        });
        let first = "code".to_owned();
        let again = plan_of(&state, |id| id == first);
        assert_eq!(again.agents[0].draft.id, "code-2".to_owned());
        assert_eq!(again.agents[1].draft.id, "code-3".to_owned());
        assert!(again.staffing.iter().all(|s| !s.default));
        assert_ne!(again.digest, plan.digest);
    }

    fn plan_of(state: &Snapshot, taken: impl Fn(&str) -> bool) -> MigrationPlan {
        plan(
            state,
            &no_profiles(),
            &none(),
            taken,
            |_, _, _| false,
            room(128),
        )
    }

    #[test]
    fn one_agent_carries_the_same_authority_on_every_project_and_holds_what_acts_beyond_them() {
        // Research conversations that read the project and use the network,
        // on two projects: one agent, granted the network on itself and
        // staffed on each project with reading it.
        let held: &[Capability] = &[Capability::ReadWorkspace, Capability::Network];
        let (_dir, mut state, first) = state(&[(Mode::Research, held)]);
        let second = Id::new_v4();
        state.projects.push(Project {
            id: second,
            name: "Ledger".into(),
            root: "/".into(),
            manager: Id::new_v4(),
        });
        let mut elsewhere = Thread::new("t".into(), Mode::Research);
        elsewhere.project = Some(second);
        elsewhere.grant.capabilities = held.iter().copied().collect();
        // The same mode with less beyond its project needs its own agent.
        let mut narrower = elsewhere.clone();
        narrower.id = Id::new_v4();
        narrower.grant.capabilities = [Capability::ReadWorkspace].into();
        state.threads.extend([elsewhere, narrower.clone()]);

        let plan = plan_of(&state, |_| false);
        let ids: Vec<_> = plan.agents.iter().map(|a| a.draft.id.as_str()).collect();
        assert_eq!(ids, ["research", "research-2"]);
        let carrier = &plan.agents[0];
        assert_eq!(carrier.draft.everywhere, [Capability::Network].into());
        assert_eq!(
            carrier.source,
            AgentSource::Conversations {
                projects: vec![first, second],
                mode: Mode::Research
            }
        );
        assert!(plan.agents[1].draft.everywhere.is_empty());
        let staffed: Vec<_> = plan
            .staffing
            .iter()
            .map(|s| {
                (
                    s.agent.as_str(),
                    s.project,
                    s.capabilities.clone(),
                    s.default,
                )
            })
            .collect();
        let read: BTreeSet<_> = [Capability::ReadWorkspace].into();
        assert_eq!(
            staffed,
            [
                ("research", first, read.clone(), true),
                ("research", second, read.clone(), true),
                ("research-2", second, read, false),
            ]
        );
        assert_eq!(plan.conversations.len(), 4);
        let narrower_agent = plan
            .conversations
            .iter()
            .find(|c| c.conversation == narrower.id)
            .map(|c| c.agent.as_str());
        assert_eq!(narrower_agent, Some("research-2"));
    }

    #[test]
    fn the_digest_names_exactly_this_plan() {
        let read: &[Capability] = &[Capability::ReadWorkspace];
        let (_dir, mut state, _) = state(&[(Mode::Code, read)]);
        let first = plan_of(&state, |_| false);
        assert_eq!(plan_of(&state, |_| false), first);
        assert_eq!(first.digest.len(), 64);
        state.threads[0].title = "renamed".into();
        assert_ne!(plan_of(&state, |_| false).digest, first.digest);
    }

    #[test]
    fn profiles_and_teams_become_agents() {
        let (_dir, state, _) = state(&[]);
        let profiles = AgentProfiles {
            profiles: vec![
                profile("lead", None),
                profile("old", Some(Mode::Code)),
                profile("reviewer", Some(Mode::Review)),
                profile("taken", Some(Mode::Code)),
            ],
            problems: vec![],
        };
        let teams = AgentTeams {
            teams: vec![AgentTeam {
                id: "crew".into(),
                name: "Crew".into(),
                description: None,
                coordinator: "lead".into(),
                members: vec!["reviewer".into(), "ghost".into()],
                instructions: "Work together.".into(),
                digest: "crew digest".into(),
            }],
            problems: vec![],
        };
        let plan = plan(
            &state,
            &profiles,
            &teams,
            |id| id == "taken",
            |kind, id, digest| {
                kind == OldFileKind::Profile && id == "old" && digest == "old digest"
            },
            room(128),
        );
        let ids: Vec<_> = plan.agents.iter().map(|a| a.draft.id.as_str()).collect();
        assert_eq!(ids, ["lead", "reviewer"]);
        let lead = &plan.agents[0];
        assert_eq!(lead.draft.function, Function::Manage);
        assert_eq!(lead.draft.routes, ["reviewer"]);
        assert_eq!(lead.draft.role, "lead role");
        assert_eq!(
            lead.draft.instructions,
            "lead instructions\n\n# Team Crew\n\nWork together."
        );
        assert_eq!(
            lead.source,
            AgentSource::Profile {
                profile: "lead".into(),
                coordinates: vec!["crew".into()],
                member_of: vec![],
            }
        );
        let reviewer = &plan.agents[1];
        assert_eq!(reviewer.draft.function, Function::Review);
        assert_eq!(
            reviewer.draft.capabilities,
            Some([Capability::ReadWorkspace].into())
        );
        assert!(reviewer.draft.instructions.ends_with("Work together."));
        assert_eq!(
            plan.notes,
            [
                MigrationNote::NoMode {
                    profile: "lead".into()
                },
                MigrationNote::IdTaken {
                    profile: "taken".into()
                },
                MigrationNote::MissingMember {
                    team: "crew".into(),
                    member: "ghost".into()
                },
            ]
        );
        assert_eq!(
            plan.old_files,
            [OldFile {
                kind: OldFileKind::Profile,
                id: "old".into(),
                digest: "old digest".into(),
            }]
        );
        assert!(plan.staffing.is_empty() && plan.conversations.is_empty());
    }

    #[test]
    fn every_agent_is_checked_before_anything_is_written() {
        let read: &[Capability] = &[Capability::ReadWorkspace];
        let (_dir, state, _) = state(&[(Mode::Code, read)]);
        let mut lead = profile("lead", Some(Mode::Code));
        lead.capabilities = Some([Capability::ReadWorkspace, Capability::WriteWorkspace].into());
        let profiles = AgentProfiles {
            profiles: vec![
                profile("boss", Some(Mode::Plan)),
                profile("broken", Some(Mode::Review)),
                profile("helper", Some(Mode::Code)),
                lead,
                profile("member", Some(Mode::Review)),
            ],
            problems: vec![],
        };
        let team = |id: &str, coordinator: &str, members: &[&str]| AgentTeam {
            id: id.into(),
            name: id.into(),
            description: None,
            coordinator: coordinator.into(),
            members: members.iter().map(|m| (*m).to_owned()).collect(),
            instructions: String::new(),
            digest: format!("{id} digest"),
        };
        let teams = AgentTeams {
            teams: vec![
                // A team with an agent that cannot be created is not
                // migrated at all, so its file is never removed.
                team("broke", "boss", &["broken", "helper"]),
                team("crew", "lead", &["member"]),
            ],
            problems: vec![],
        };
        // Room for two agents: the conversations' carrier does not fit.
        let plan = plan(
            &state,
            &profiles,
            &teams,
            |_| false,
            |_, _, _| false,
            room(2),
        );
        let ids: Vec<_> = plan.agents.iter().map(|a| a.draft.id.as_str()).collect();
        assert_eq!(ids, ["lead", "member"]);
        let lead = &plan.agents[0].draft;
        // A Manage coordinator cannot write the workspace its profile could.
        assert_eq!(lead.function, Function::Manage);
        assert_eq!(lead.capabilities, Some([Capability::ReadWorkspace].into()));
        assert_eq!(lead.routes, ["member"]);
        let carrier = "code".to_owned();
        assert_eq!(
            plan.notes,
            [
                MigrationNote::Invalid {
                    agent: "broken".into(),
                    reason: "too long".into()
                },
                MigrationNote::Narrowed {
                    agent: "lead".into(),
                    dropped: vec![Capability::WriteWorkspace]
                },
                MigrationNote::TeamIncomplete {
                    team: "broke".into(),
                    agent: "boss".into()
                },
                MigrationNote::TeamIncomplete {
                    team: "broke".into(),
                    agent: "helper".into()
                },
                MigrationNote::NoRoom { agent: carrier },
            ]
        );
        assert!(plan.staffing.is_empty() && plan.conversations.is_empty());
    }

    #[test]
    fn a_group_with_no_free_id_stays_without_an_agent() {
        let read: &[Capability] = &[Capability::ReadWorkspace];
        let (_dir, state, _project) = state(&[(Mode::Code, read)]);
        let plan = plan_of(&state, |_| true);
        assert!(plan.agents.is_empty() && plan.conversations.is_empty());
        assert_eq!(
            plan.notes,
            [MigrationNote::NoRoom {
                agent: "code".to_owned()
            }]
        );
    }

    #[test]
    fn a_team_that_does_not_fit_leaves_its_room_to_later_agents() {
        let read: &[Capability] = &[Capability::ReadWorkspace];
        let (_dir, state, _project) = state(&[(Mode::Code, read)]);
        let profiles = AgentProfiles {
            profiles: vec![
                profile("lead", Some(Mode::Code)),
                profile("member", Some(Mode::Review)),
            ],
            problems: vec![],
        };
        let teams = AgentTeams {
            teams: vec![AgentTeam {
                id: "crew".into(),
                name: "Crew".into(),
                description: None,
                coordinator: "lead".into(),
                members: vec!["member".into()],
                instructions: String::new(),
                digest: "crew digest".into(),
            }],
            problems: vec![],
        };
        let plan = plan(
            &state,
            &profiles,
            &teams,
            |_| false,
            |_, _, _| false,
            room(1),
        );
        let carrier = "code".to_owned();
        let ids: Vec<_> = plan.agents.iter().map(|a| a.draft.id.clone()).collect();
        assert_eq!(ids, std::slice::from_ref(&carrier));
        assert_eq!(plan.conversations.len(), 2);
        assert_eq!(
            plan.notes,
            [
                MigrationNote::NoRoom {
                    agent: "lead".into()
                },
                MigrationNote::NoRoom {
                    agent: "member".into()
                },
            ]
        );
    }

    #[test]
    fn an_old_file_is_kept_while_it_is_the_only_copy_or_work_still_reads_it() {
        use a206_core::operations::{WorkAssignee, WorkItem, WorkPriority, WorkStatus};
        let (_dir, mut state, project) = state(&[]);
        let item = |assignee: WorkAssignee, status| WorkItem {
            id: Id::new_v4(),
            project,
            parent: None,
            goal: None,
            title: "Release".into(),
            description: String::new(),
            status,
            priority: WorkPriority::Normal,
            assignee: Some(assignee),
            requested_capabilities: BTreeSet::new(),
            blocked_reason: None,
            thread: None,
            brief_admitted: false,
            run_state: None,
            run_error: None,
            revision: 1,
        };
        state.work_items = vec![
            item(WorkAssignee::Profile("busy".into()), WorkStatus::Todo),
            // Finished work reads nothing.
            item(WorkAssignee::Profile("done".into()), WorkStatus::Done),
        ];
        let profiles = AgentProfiles {
            profiles: ["busy", "done", "gone"]
                .into_iter()
                .map(|id| profile(id, Some(Mode::Code)))
                .collect(),
            problems: vec![],
        };
        let plan = plan(
            &state,
            &profiles,
            &none(),
            |_| true,
            |_, _, _| true,
            room(128),
        );
        let ids: Vec<_> = plan.old_files.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["done"]);
        assert_eq!(
            plan.notes,
            [
                MigrationNote::Kept {
                    kind: OldFileKind::Profile,
                    id: "busy".into(),
                    why: KeptBecause::WorkItems { count: 1 }
                },
                MigrationNote::Kept {
                    kind: OldFileKind::Profile,
                    id: "gone".into(),
                    why: KeptBecause::AgentMissing
                },
            ]
        );
    }

    #[test]
    fn a_team_that_stays_keeps_the_profiles_it_reads() {
        let (_dir, state, _) = state(&[]);
        let profiles = AgentProfiles {
            profiles: ["gone", "solo", "writer"]
                .into_iter()
                .map(|id| profile(id, Some(Mode::Code)))
                .collect(),
            problems: vec![],
        };
        // Its coordinator's agent was deleted after the migration.
        let teams = AgentTeams {
            teams: vec![AgentTeam {
                id: "crew".into(),
                name: "Crew".into(),
                description: None,
                coordinator: "gone".into(),
                members: vec!["writer".into()],
                instructions: String::new(),
                digest: "crew digest".into(),
            }],
            problems: vec![],
        };
        let plan = plan(
            &state,
            &profiles,
            &teams,
            |_| true,
            |_, _, _| true,
            room(128),
        );
        let ids: Vec<_> = plan.old_files.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["solo"]);
        let kept = |kind, id: &str, why| MigrationNote::Kept {
            kind,
            id: id.into(),
            why,
        };
        assert_eq!(
            plan.notes,
            [
                kept(OldFileKind::Team, "crew", KeptBecause::AgentMissing),
                kept(OldFileKind::Profile, "gone", KeptBecause::AgentMissing),
                kept(
                    OldFileKind::Profile,
                    "writer",
                    KeptBecause::Team {
                        team: "crew".into()
                    }
                ),
            ]
        );
    }
}
