//! Agent profiles and teams in the gateway's profile (`<data dir>/agent-
//! profiles/`, `<data dir>/agent-teams/`), read when used so an edited file
//! applies to the next subagent started from it. A subagent keeps the
//! profile and team it was created with.
use super::*;
use crate::{agent_profiles, agent_teams};
use a206_core::{
    AgentProfile, AgentProfileDraft, AgentProfiles, AgentTeam, AgentTeamDraft, AgentTeams,
    ThreadTeam,
};
use std::path::PathBuf;

impl Gateway {
    pub(super) fn state_dir(&self, name: &str) -> Result<PathBuf> {
        Ok(self.lock()?.root.join(name))
    }
    pub(super) async fn agent_profiles(&self) -> Result<AgentProfiles> {
        let root = self.state_dir(a206_core::profiles::DIRECTORY)?;
        Ok(tokio::task::spawn_blocking(move || agent_profiles::load(&root)).await??)
    }
    pub(super) async fn agent_profile(&self, id: String) -> Result<AgentProfile> {
        let root = self.state_dir(a206_core::profiles::DIRECTORY)?;
        Ok(tokio::task::spawn_blocking(move || agent_profiles::find(&root, &id)).await??)
    }
    pub(super) async fn agent_teams(&self) -> Result<AgentTeams> {
        let root = self.state_dir(a206_core::teams::DIRECTORY)?;
        Ok(tokio::task::spawn_blocking(move || agent_teams::load(&root)).await??)
    }
    pub(super) async fn agents(&self) -> Result<a206_core::Agents> {
        let root = self.state_dir(a206_core::agents::DIRECTORY)?;
        Ok(tokio::task::spawn_blocking(move || crate::agents::load(&root)).await??)
    }
    pub(super) async fn agent(&self, id: String) -> Result<a206_core::Agent> {
        let root = self.state_dir(a206_core::agents::DIRECTORY)?;
        Ok(tokio::task::spawn_blocking(move || crate::agents::find(&root, &id)).await??)
    }
    pub(super) async fn save_agent_profile(
        &self,
        draft: AgentProfileDraft,
        expected_digest: Option<String>,
    ) -> Result<()> {
        let root = self.state_dir(a206_core::profiles::DIRECTORY)?;
        Ok(tokio::task::spawn_blocking(move || {
            agent_profiles::save(&root, draft, expected_digest.as_deref()).map(|_| ())
        })
        .await??)
    }
    pub(super) async fn save_agent_team(
        &self,
        draft: AgentTeamDraft,
        expected_digest: Option<String>,
    ) -> Result<()> {
        let teams = self.state_dir(a206_core::teams::DIRECTORY)?;
        let profiles = self.state_dir(a206_core::profiles::DIRECTORY)?;
        Ok(tokio::task::spawn_blocking(move || {
            agent_teams::save(&teams, &profiles, draft, expected_digest.as_deref()).map(|_| ())
        })
        .await??)
    }
    /// Team `id`, with its coordinator profile and a record of its members
    /// as their profiles are now.
    pub(super) async fn agent_team(
        &self,
        id: String,
    ) -> Result<(AgentTeam, AgentProfile, ThreadTeam)> {
        let teams = self.state_dir(a206_core::teams::DIRECTORY)?;
        let profiles = self.state_dir(a206_core::profiles::DIRECTORY)?;
        Ok(tokio::task::spawn_blocking(move || {
            let team = agent_teams::find(&teams, &id)?;
            let coordinator =
                agent_profiles::find(&profiles, &team.coordinator).map_err(|source| {
                    agent_teams::TeamError::Member {
                        member: team.coordinator.clone(),
                        source,
                    }
                })?;
            let members = team
                .members
                .iter()
                .map(|m| (m.clone(), agent_profiles::find(&profiles, m)));
            let record = agent_teams::coordinate(&team, &coordinator, members)?;
            Ok::<_, agent_teams::TeamError>((team, coordinator, record))
        })
        .await??)
    }
}

impl Gateway {
    pub(super) async fn create_subagent(&self, parent: Id, spawn: Spawn) -> Result<Reply> {
        super::not_agent_only(spawn.mode)?;
        let profile = match spawn.profile.clone() {
            Some(id) => Some(self.agent_profile(id).await?),
            None => None,
        };
        let mut store = self.lock()?;
        let thread = subagent(&store, parent, spawn, profile.as_ref())?;
        store.state.threads.push(thread.clone());
        store.persist(Some(EventKind::ThreadCreated { id: thread.id }))?;
        Ok(Reply::Thread(Box::new(thread)))
    }

    /// See [`Command::CreateHelper`](a206_core::Command::CreateHelper). The
    /// agent that carries `parent`'s run and the one the helper works as
    /// are read as their definitions are now, under the state lock.
    pub(super) fn create_helper(
        &self,
        parent: Id,
        title: String,
        model: a206_core::ModelKey,
        requested: std::collections::BTreeSet<a206_core::Capability>,
        borrow: Option<String>,
    ) -> Result<Reply> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        validate_model(&store.state, &model)?;
        let parent_thread = store.thread(parent)?;
        check(
            parent_thread.subagent_models.contains(&model),
            GatewayError::Denied("model is not one of this agent's helper models"),
        )?;
        // An agent whose own capabilities turn helpers off starts none
        // (RUN-058).
        check(
            parent_thread.agent.is_none()
                || parent_thread
                    .grant
                    .capabilities
                    .contains(&a206_core::Capability::SpawnAgent),
            GatewayError::Denied("this agent may not start helpers"),
        )?;
        let carrier = carrier(&store, parent)?.ok_or(GatewayError::Denied(
            "helpers that work as an agent start only in an agent's conversation",
        ))?;
        let carrying = crate::agents::find(&agents, &carrier)?;
        let works_as = match borrow {
            None => carrying,
            Some(other) => {
                let definition = &carrying.definition;
                if !definition.routes.contains(&other) {
                    return Err(GatewayError::NotRouted {
                        agent: carrier,
                        to: other,
                        routes: definition.routes.clone(),
                        reviewers: definition.reviewers.clone(),
                    });
                }
                crate::agents::find(&agents, &other)?
            }
        };
        let mode = works_as.definition.function.mode();
        let mut thread = super::threads::new_thread(title, mode);
        thread.project = parent_thread.project;
        thread.parent = Some(parent);
        thread.approval_mode = parent_thread.approval_mode;
        thread.model = Some(model.clone());
        thread.grant = parent_thread.grant.attenuate(
            mode,
            &Grant {
                capabilities: requested,
                models: [model].into(),
            },
            &works_as.ceiling(),
        );
        thread.works_as = Some(Box::new(a206_core::agents::ThreadAgent::from(&works_as)));
        store.state.threads.push(thread.clone());
        store.persist(Some(EventKind::ThreadCreated { id: thread.id }))?;
        Ok(Reply::Thread(Box::new(thread)))
    }

    /// Start `team` on `parent`: a subagent from the coordinator profile,
    /// created as `CreateProfileSubagent` creates one, that may delegate to
    /// the subagent models `parent` permits, with `parent`'s tool
    /// permissions, only from the team's member profiles.
    pub(super) async fn start_team(&self, parent: Id, team: String, spawn: Spawn) -> Result<Reply> {
        super::not_agent_only(spawn.mode)?;
        let (_, coordinator, record) = self.agent_team(team).await?;
        let mut store = self.lock()?;
        let parent_thread = store.thread(parent)?;
        check(parent_thread.team.is_none(), agent_teams::TeamError::Nested)?;
        let (models, permissions) = (
            parent_thread.subagent_models.clone(),
            parent_thread.strictest_tool_settings(),
        );
        let mut thread = subagent(&store, parent, spawn, Some(&coordinator))?;
        thread.subagent_models = models;
        thread.tool_permissions = permissions;
        thread.team = Some(Box::new(record));
        store.state.threads.push(thread.clone());
        store.persist(Some(EventKind::ThreadCreated { id: thread.id }))?;
        Ok(Reply::Thread(Box::new(thread)))
    }
}

/// The agent whose run `conversation` is part of: its own, or its nearest
/// ancestor's. `None` when no conversation of the chain belongs to a
/// (living) agent.
pub(super) fn carrier(store: &crate::store::Store, conversation: Id) -> Result<Option<String>> {
    let mut current = Some(conversation);
    for _ in 0..=store.state.threads.len() {
        let Some(id) = current else {
            return Ok(None);
        };
        let thread = store.thread(id)?;
        if let Some(agent) = &thread.agent {
            return Ok((!agent.deleted).then(|| agent.id.clone()));
        }
        current = thread.parent;
    }
    Err(GatewayError::Invalid("conversation delegation is circular"))
}

/// A subagent of `parent` as `spawn` asks for it, started from `profile`,
/// checked against `parent`'s subagent models, grant and team.
pub(super) fn subagent(
    store: &crate::store::Store,
    parent: Id,
    spawn: Spawn,
    profile: Option<&AgentProfile>,
) -> Result<Thread> {
    let Spawn {
        title,
        mode,
        model,
        requested,
        ..
    } = spawn;
    super::not_agent_only(mode)?;
    validate_model(&store.state, &model)?;
    let parent_thread = store.thread(parent)?;
    check(
        parent_thread.subagent_models.contains(&model),
        GatewayError::Denied("model is not permitted for this thread's subagents"),
    )?;
    let team = agent_teams::join(
        parent_thread.team.as_deref(),
        profile.map(|p| p.id.as_str()),
    )?;
    let requested = match profile {
        Some(profile) => agent_profiles::admit(
            profile,
            mode,
            &model,
            &parent_thread.subagent_models,
            &store.state.settings.providers,
            requested,
        )?,
        None => requested,
    };
    let mut thread = super::threads::new_thread(title, mode);
    thread.project = parent_thread.project;
    thread.parent = Some(parent);
    // A helper asks as often as its parent (D-21); the parent's mode keeps
    // capping it at every call anyway.
    thread.approval_mode = parent_thread.approval_mode;
    thread.model = Some(model.clone());
    thread.profile = profile.map(|p| Box::new(p.into()));
    thread.team = team.map(Box::new);
    thread.grant = parent_thread.grant.attenuate(
        mode,
        &Grant {
            capabilities: requested,
            models: [model].into(),
        },
        &mode.ceiling(),
    );
    Ok(thread)
}
