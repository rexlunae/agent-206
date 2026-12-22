//! Staffing: the authority the user gives an agent on one project (AGT-030).
//!
//! A record names the agent and the project, the capabilities granted there
//! (never above the agent's ceiling), its tool settings, its run budget and
//! an optional daily token budget. Only the user's typed commands change
//! staffing; each change names the record it replaces, so two clients cannot
//! overwrite each other's edits. Each staffed project has exactly one
//! default agent (AGT-032).
use super::{Gateway, GatewayError, Result, check, poisoned};
use crate::store::Store;
use a206_core::{
    Agent, EventKind, Id, Reply, Snapshot, Staffing, Thread, ToolBudget,
    agents::{MAX_STAFFED_TOOLS, ThreadAgent},
};

/// Refuse a run of an agent's conversation, or of a helper under one,
/// unless the agent is staffed on the conversation's project (AGT-031) and
/// not disabled (AGT-007), as its definition in `agents` says now. Other
/// conversations pass.
pub(super) fn check_staffed(
    state: &Snapshot,
    thread: &Thread,
    agents: &std::path::Path,
) -> Result<()> {
    // The conversation and each ancestor, so a helper stops with its agent.
    let mut current = Some(thread);
    let mut depth = 0;
    while let Some(t) = current {
        if let Some(agent) = &t.agent {
            check(
                !agent.deleted,
                GatewayError::AgentUnavailable("this conversation's agent was deleted"),
            )?;
            check(
                t.project.is_some_and(|project| {
                    state
                        .staffing
                        .iter()
                        .any(|s| s.project == project && s.agent == agent.id)
                }),
                GatewayError::AgentUnavailable(
                    "this agent is no longer staffed on the conversation's project",
                ),
            )?;
            let definition: Agent = crate::agents::find(agents, &agent.id)?;
            check(
                !definition.definition.disabled,
                GatewayError::AgentUnavailable("this conversation's agent is disabled"),
            )?;
        }
        depth += 1;
        check(
            depth <= 64,
            GatewayError::Invalid("conversation delegation is too deep"),
        )?;
        current = t.parent.and_then(|p| state.thread(p));
    }
    Ok(())
}

/// The agent whose day a run of `thread` counts against, and the project:
/// the conversation's own agent, or for a helper, the nearest ancestor's.
fn counted_agent<'a>(state: &'a Snapshot, thread: &'a Thread) -> Option<(&'a str, Id)> {
    let mut current = Some(thread);
    // Bounded as admission bounds delegation.
    for _ in 0..=64 {
        let t = current?;
        if let Some(agent) = &t.agent {
            return Some((agent.id.as_str(), t.project?));
        }
        current = t.parent.and_then(|p| state.thread(p));
    }
    None
}

/// The day Unix second `at` falls on in `zone`, as `2026-12-12`.
pub(super) fn day_of(at: u64, zone: &jiff::tz::TimeZone) -> String {
    let at = i64::try_from(at)
        .ok()
        .and_then(|at| jiff::Timestamp::from_second(at).ok())
        .unwrap_or(jiff::Timestamp::MAX);
    at.to_zoned(zone.clone()).date().to_string()
}

/// Today in the user's zone, which is the zone of the computer the gateway
/// runs on, as for schedules without a zone of their own.
fn today() -> String {
    day_of(crate::provider::now(), &jiff::tz::TimeZone::system())
}

/// Count one model response's `usage` against the day of the agent that
/// `thread` runs for (AUTH-052). Other conversations count nothing.
pub(super) fn count_day_tokens(store: &Store, thread: Id, usage: &a206_core::Usage) -> Result<()> {
    let Some(thread) = store.state.thread(thread) else {
        return Ok(());
    };
    let Some((agent, project)) = counted_agent(&store.state, thread) else {
        return Ok(());
    };
    store.add_day_tokens(agent, project, &today(), usage)?;
    Ok(())
}

/// The daily token budget of the agent `thread` runs for, if it has one.
pub(super) fn day_budget_of(store: &Store, thread: Id) -> Option<u64> {
    let thread = store.state.thread(thread)?;
    let (agent, project) = counted_agent(&store.state, thread)?;
    day_budget(&store.state, agent, project)
}

/// Refuse starting a run of `thread` when the agent it runs for has used
/// its day's token budget on the conversation's project (AUTH-052), or a
/// response that day could not be measured.
pub(super) fn check_day_budget(store: &Store, thread: &Thread) -> Result<()> {
    let Some((agent, project)) = counted_agent(&store.state, thread) else {
        return Ok(());
    };
    check(
        !day_budget_reached(store, agent, project)?,
        GatewayError::AgentUnavailable(DAY_BUDGET_REACHED),
    )
}

/// Why a run of an agent out of today's tokens does not start.
pub(super) const DAY_BUDGET_REACHED: &str =
    "this agent has used its tokens for today on this project; it starts runs here again tomorrow";

/// Whether `agent` has used its day's token budget on `project`.
pub(super) fn day_budget_reached(store: &Store, agent: &str, project: Id) -> Result<bool> {
    Ok(match day_budget(&store.state, agent, project) {
        Some(budget) => store.day_tokens(agent, project, &today())?.reached(budget),
        None => false,
    })
}

fn day_budget(state: &Snapshot, agent: &str, project: Id) -> Option<u64> {
    state
        .staffing
        .iter()
        .find(|s| s.project == project && s.agent == agent)
        .and_then(|s| s.daily_tokens)
}

/// Refuse changing a grant, tool setting, budget or mode on an agent's
/// conversation: its staffing sets those (AGT-030).
pub(super) fn check_not_staffed(thread: &Thread) -> Result<()> {
    check(
        thread.agent.is_none(),
        GatewayError::Denied(
            "an agent's conversation takes its permissions and budget from the agent's staffing on the project",
        ),
    )
}

/// Give `thread` the authority `staffing` grants `agent` there: what the
/// agent holds on the project (its staffing's grant toward the project and
/// its own grant beyond it, within its ceiling), the tool settings and the
/// run budget. The agent's own tool settings only tighten here; any that
/// loosen wait for the conversation's next run ([`grant_for_run`]).
fn apply(thread: &mut Thread, staffing: &Staffing, agent: &Agent) {
    thread.grant.capabilities = agent.holds(&staffing.capabilities);
    thread.tool_permissions = staffing.tool_permissions.clone();
    thread.agent_tool_permissions = tighten(
        &thread.agent_tool_permissions,
        &agent.definition.tool_permissions,
    );
    thread.tool_budget = staffing.budget;
    // Staffed again after a removal: the staffing's tools apply once more.
    thread.named_tools = None;
}

/// What agent conversation `thread` may hold now: what its agent holds on
/// its project, nothing once it is unstaffed there; `None` when it is no
/// agent's conversation or its agent cannot be read (its runs are refused
/// then, [`check_staffed`]).
fn held_now(
    state: &Snapshot,
    agents: &std::path::Path,
    thread: &Thread,
) -> Option<(
    std::collections::BTreeSet<a206_core::Capability>,
    std::collections::BTreeMap<String, a206_core::ToolPermission>,
)> {
    let agent = thread.agent.as_ref().filter(|a| !a.deleted)?;
    let definition = crate::agents::find(agents, &agent.id).ok()?;
    let held = state
        .staffing
        .iter()
        .find(|s| Some(s.project) == thread.project && s.agent == agent.id)
        .map(|s| definition.holds(&s.capabilities))
        .unwrap_or_default();
    Some((held, definition.definition.tool_permissions))
}

/// Narrow each agent conversation to what its agent holds now, so one
/// saved under an older rule (a project's grant of what acts beyond it)
/// keeps nothing its agent no longer holds, nor do its helpers, whose
/// grants every ancestor's bounds. Nothing is widened. Returns the
/// conversations changed.
pub(super) fn narrow_agent_conversations(
    state: &mut Snapshot,
    agents: &std::path::Path,
) -> Vec<Id> {
    let held: Vec<(Id, std::collections::BTreeSet<a206_core::Capability>)> = state
        .threads
        .iter()
        .filter_map(|t| held_now(state, agents, t).map(|(h, _)| (t.id, h)))
        .collect();
    let mut changed = vec![];
    for (id, held) in held {
        if let Some(thread) = state.threads.iter_mut().find(|t| t.id == id)
            && !thread.grant.capabilities.is_subset(&held)
        {
            thread.grant.capabilities.retain(|c| held.contains(c));
            changed.push(id);
        }
    }
    changed
}

/// Set agent conversation `thread`'s helper models from its agent, once,
/// when it may start helpers now and they were never set: when its agent
/// turned helpers on after it started, or it started before every agent
/// could (RUN-058). An agent naming helper models leaves them to the user;
/// one naming none lends its own model. Called as a run is admitted, after
/// its grant is installed.
pub(super) fn set_helper_models_once(thread: &mut Thread, agents: &std::path::Path) {
    if thread.helper_models_set
        || !thread
            .grant
            .capabilities
            .contains(&a206_core::Capability::SpawnAgent)
    {
        return;
    }
    let Some(agent) = thread.agent.as_ref().filter(|a| !a.deleted) else {
        return;
    };
    let Ok(definition) = crate::agents::find(agents, &agent.id) else {
        return;
    };
    if definition.definition.helper_models.is_empty() && thread.subagent_models.is_empty() {
        // No model yet: wait for the user to choose one (a later run).
        let Some(model) = thread.model.clone() else {
            return;
        };
        thread.subagent_models.insert(model.clone());
        thread.grant.models.insert(model);
    }
    thread.helper_models_set = true;
}

/// What an agent conversation holds for a run: its capabilities and its
/// agent's tool settings.
pub(super) type RunGrant = (
    std::collections::BTreeSet<a206_core::Capability>,
    std::collections::BTreeMap<String, a206_core::ToolPermission>,
);

/// What agent conversation `thread`, about to run, is to hold: exactly what
/// its agent holds now. An edit to the agent widens a conversation only
/// from its next run (AGT-006), while narrowing applies at once. The caller
/// installs it with [`swap_grant`] only once the run is admitted, so a
/// refused send changes nothing. `None` when `thread` is no agent's
/// conversation.
pub(super) fn grant_for_run(
    state: &Snapshot,
    agents: &std::path::Path,
    thread: &Thread,
) -> Option<RunGrant> {
    held_now(state, agents, thread)
}

/// Give `thread` `grant`, returning what it held before.
pub(super) fn swap_grant(thread: &mut Thread, (held, tools): RunGrant) -> RunGrant {
    (
        std::mem::replace(&mut thread.grant.capabilities, held),
        std::mem::replace(&mut thread.agent_tool_permissions, tools),
    )
}

/// The agent tool settings a conversation holding `current` keeps when its
/// agent's become `next`, before its next run: each only where it is no
/// looser. A tool `next` sets that `current` does not is taken only when it
/// denies or asks, never at Allow, which may be looser than the tool's own
/// default; one `current` allows that `next` leaves unset goes back to its
/// default, no looser than Allow. Any other loosening waits for the run.
pub(super) fn tighten(
    current: &std::collections::BTreeMap<String, a206_core::ToolPermission>,
    next: &std::collections::BTreeMap<String, a206_core::ToolPermission>,
) -> std::collections::BTreeMap<String, a206_core::ToolPermission> {
    use a206_core::ToolPermission::Allow;
    let mut kept: std::collections::BTreeMap<_, _> = current
        .iter()
        .filter_map(|(tool, held)| match next.get(tool) {
            Some(set) => Some((tool.clone(), (*held).min(*set))),
            None => (*held != Allow).then(|| (tool.clone(), *held)),
        })
        .collect();
    for (tool, set) in next {
        if *set != Allow {
            kept.entry(tool.clone()).or_insert(*set);
        }
    }
    kept
}

/// Narrow each of `agent`'s conversations to what its new definition gives
/// on its project, at once (AGT-006, AUTH-032); a grant it gained applies
/// from each conversation's next run. Returns the conversations changed.
fn regrant(state: &mut Snapshot, agent: &Agent) -> Vec<Id> {
    let mut changed = vec![];
    let staffing = state.staffing.clone();
    for thread in state.threads.iter_mut().filter(|t| {
        t.agent
            .as_ref()
            .is_some_and(|a| a.id == agent.id() && !a.deleted)
    }) {
        let held = staffing
            .iter()
            .find(|s| Some(s.project) == thread.project && s.agent == agent.id())
            .map(|s| agent.holds(&s.capabilities))
            .unwrap_or_default();
        // Tool settings tighten at once and loosen from the next run.
        let tools = tighten(
            &thread.agent_tool_permissions,
            &agent.definition.tool_permissions,
        );
        if !thread.grant.capabilities.is_subset(&held) || thread.agent_tool_permissions != tools {
            thread.grant.capabilities.retain(|c| held.contains(c));
            thread.agent_tool_permissions = tools;
            changed.push(thread.id);
        }
    }
    changed
}

/// The provider model an agent names: the one entry with its name, on the
/// connection it labels when it labels one, across every configured
/// connection's catalog, fresh or not, so an expired listing cannot hide a
/// second match. That one entry's catalog must be fresh. None, several, or
/// a stale one is refused, never replaced by another model.
fn resolve(
    catalogs: &[a206_core::Catalog],
    providers: &[a206_core::ProviderConfig],
    now: u64,
    named: &a206_core::AgentModel,
) -> Result<a206_core::ModelKey> {
    let configured = |provider: &Id| {
        providers.iter().any(|p| {
            p.id == *provider
                && named
                    .connection
                    .as_ref()
                    .is_none_or(|label| p.label == *label)
        })
    };
    let matches: std::collections::BTreeMap<&a206_core::ModelKey, bool> = catalogs
        .iter()
        .filter(|c| configured(&c.provider))
        .flat_map(|c| {
            let fresh = !c.stale(now);
            c.models
                .iter()
                .filter(|m| m.key.model == named.model && m.key.provider == c.provider)
                .map(move |m| (&m.key, fresh))
        })
        .fold(Default::default(), |mut found, (key, fresh)| {
            *found.entry(key).or_insert(false) |= fresh;
            found
        });
    let mut found = matches.into_iter();
    match (found.next(), found.next()) {
        (Some((key, true)), None) => Ok(key.clone()),
        (Some((_, false)), None) => Err(GatewayError::CatalogExpired),
        (None, _) => Err(GatewayError::Conflict(
            "a model this agent names is not listed by any provider catalog; refresh the provider or edit the agent",
        )),
        (Some(_), Some(_)) => Err(GatewayError::Conflict(
            "several connections list a model this agent names; name its connection in the agent",
        )),
    }
}

/// Most agents staffed on one project.
pub(crate) const MAX_PER_PROJECT: usize = 64;

impl Gateway {
    pub(super) fn set_staffing(
        &self,
        mut staffing: Staffing,
        expected: Option<Staffing>,
    ) -> Result<Reply> {
        // A tool named by its old name is set under its new one (RUN-054).
        a206_core::tools::rename_sent_tools(&mut staffing.tool_permissions);
        let budget = staffing.budget;
        check(
            (1..=ToolBudget::MAX).contains(&budget.rounds)
                && budget.tool_calls <= ToolBudget::MAX
                && budget.tokens != Some(0)
                && staffing.daily_tokens != Some(0),
            GatewayError::Invalid(
                "run budgets are 1–256 rounds, 0–256 tool calls and at least one token; a daily budget is at least one token",
            ),
        )?;
        check(
            staffing.tool_permissions.len() <= MAX_STAFFED_TOOLS
                && staffing
                    .tool_permissions
                    .keys()
                    .all(|tool| crate::tools::valid_name(tool)),
            GatewayError::Invalid(
                "a staffing record sets at most 1024 tools, each named by 1–64 ASCII letters, digits, `_` or `-`",
            ),
        )?;
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        // The agent must be usable now; its ceiling bounds the grant. It is
        // read under the state lock so a delete cannot slip in between.
        let agent = crate::agents::find(&agents, &staffing.agent)?;
        check(
            staffing.capabilities.iter().all(|c| c.toward_project()),
            GatewayError::Invalid(
                "a project's staffing grants only what acts on that project; grant the rest on the agent",
            ),
        )?;
        check(
            staffing.capabilities.is_subset(&agent.ceiling()),
            GatewayError::Denied(
                "an agent cannot be granted more than its function and definition allow",
            ),
        )?;
        check(
            store
                .state
                .projects
                .iter()
                .any(|p| p.id == staffing.project),
            GatewayError::NotFound("project not found"),
        )?;
        let on_project = |s: &Staffing| s.project == staffing.project;
        let current = store
            .state
            .staffing
            .iter()
            .position(|s| on_project(s) && s.agent == staffing.agent);
        check(
            current.map(|i| &store.state.staffing[i]) == expected.as_ref(),
            GatewayError::Conflict("this staffing changed; reload before saving"),
        )?;
        let others = store
            .state
            .staffing
            .iter()
            .filter(|s| on_project(s) && s.agent != staffing.agent)
            .count();
        check(
            current.is_some() || others < MAX_PER_PROJECT,
            GatewayError::Invalid("a project has at most 64 staffed agents"),
        )?;
        match current.map(|i| store.state.staffing[i].default) {
            // The first agent on a project is its default.
            None if others == 0 => staffing.default = true,
            // The default stays until another is made default.
            Some(true) => staffing.default = true,
            _ => {}
        }
        if staffing.default {
            for other in store.state.staffing.iter_mut().filter(|s| on_project(s)) {
                other.default = false;
            }
        }
        let project = staffing.project;
        // The agent's conversations on the project take the new authority
        // at once; running calls re-check it (AUTH-032).
        let mut changed = vec![];
        for thread in store.state.threads.iter_mut().filter(|t| {
            t.project == Some(project)
                && t.agent
                    .as_ref()
                    .is_some_and(|a| a.id == staffing.agent && !a.deleted)
        }) {
            apply(thread, &staffing, &agent);
            changed.push(thread.id);
        }
        match current {
            Some(i) => store.state.staffing[i] = staffing,
            None => store.state.staffing.push(staffing),
        }
        // One transaction: the staffing and every conversation it governs
        // change together or not at all.
        let mut events = vec![EventKind::ProjectChanged { id: project }];
        events.extend(
            changed
                .into_iter()
                .map(|id| EventKind::ThreadChanged { id }),
        );
        store.persist_all(events)?;
        drop(store);
        self.policy_changed();
        // Background work beyond the new grants stops.
        self.grants_changed()?;
        Ok(Reply::Ok)
    }

    pub(super) fn remove_staffing(&self, expected: Staffing) -> Result<Reply> {
        let mut store = self.lock()?;
        let index = store
            .state
            .staffing
            .iter()
            .position(|s| *s == expected)
            .ok_or(GatewayError::Conflict(
                "this staffing changed; reload before removing it",
            ))?;
        let others = store
            .state
            .staffing
            .iter()
            .filter(|s| s.project == expected.project && s.agent != expected.agent)
            .count();
        check(
            !expected.default || others == 0,
            GatewayError::Conflict(
                "make another agent the project's default before removing this one",
            ),
        )?;
        store.state.staffing.remove(index);
        // The agent's conversations there lose every grant and tool setting,
        // so their helpers, which are bounded by them, lose them too; their
        // runs and their helpers' runs stop (AGT-033).
        let mut withdrawn = vec![];
        for thread in store.state.threads.iter_mut().filter(|t| {
            t.project == Some(expected.project)
                && t.agent.as_ref().is_some_and(|a| a.id == expected.agent)
        }) {
            // Every tool is denied: settings it had become Deny, and an empty
            // task scope denies the rest, here and in every helper below.
            thread.grant.capabilities.clear();
            for permission in thread
                .tool_permissions
                .values_mut()
                .chain(thread.agent_tool_permissions.values_mut())
            {
                *permission = a206_core::ToolPermission::Deny;
            }
            thread.named_tools = Some(Default::default());
            // The one tool a task scope never leaves out (RUN-059) is
            // denied by name.
            thread.tool_permissions.insert(
                crate::delegation_tool::REPORT.to_owned(),
                a206_core::ToolPermission::Deny,
            );
            withdrawn.push(thread.id);
        }
        let mut stopped: std::collections::BTreeSet<Id> = withdrawn.iter().copied().collect();
        // Every descendant of a withdrawn conversation, however deep.
        loop {
            let more: Vec<Id> = store
                .state
                .threads
                .iter()
                .filter(|t| {
                    t.parent.is_some_and(|p| stopped.contains(&p)) && !stopped.contains(&t.id)
                })
                .map(|t| t.id)
                .collect();
            if more.is_empty() {
                break;
            }
            stopped.extend(more);
        }
        // One transaction, so a failure leaves the staffing in place to
        // remove again, never withdrawn with its work still running.
        let mut events = vec![EventKind::ProjectChanged {
            id: expected.project,
        }];
        events.extend(
            withdrawn
                .into_iter()
                .map(|id| EventKind::ThreadChanged { id }),
        );
        store.persist_all(events)?;
        let running = self.running.lock().map_err(poisoned("run"))?;
        for id in &stopped {
            if let Some(token) = running.get(id) {
                token.cancel();
            }
        }
        drop(running);
        drop(store);
        self.policy_changed();
        // Background work beyond the withdrawn grants stops.
        self.grants_changed()?;
        Ok(Reply::Ok)
    }

    pub(super) fn start_agent_conversation(
        &self,
        project: Id,
        agent: String,
        title: String,
    ) -> Result<Reply> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        let thread = agent_thread(&store.state, &agents, project, &agent, title)?;
        store.state.threads.push(thread.clone());
        store.persist(Some(EventKind::ThreadCreated { id: thread.id }))?;
        Ok(Reply::Thread(Box::new(thread)))
    }

    /// The project's `SOUL.md` and `IDENTITY.md`, read through the confined
    /// instruction reader, offered as its default agent's personality
    /// (AGT-024). Nothing is changed: the user saves the proposal, if they
    /// accept it, as an agent update guarded by the digest returned here.
    pub(super) async fn personality_proposal(
        &self,
        project: Id,
    ) -> Result<a206_core::PersonalityProposal> {
        let (root, agent) = {
            let store = self.lock()?;
            let root = store
                .state
                .projects
                .iter()
                .find(|p| p.id == project)
                .map(|p| std::path::PathBuf::from(&p.root))
                .ok_or(GatewayError::NotFound("project not found"))?;
            let agent = store
                .state
                .staffing
                .iter()
                .find(|s| s.project == project && s.default)
                .map(|s| s.agent.clone())
                .ok_or(GatewayError::NotFound(
                    "this project has no default agent; staff an agent on it first",
                ))?;
            (root, agent)
        };
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let agent =
            tokio::task::spawn_blocking(move || crate::agents::find(&agents, &agent)).await??;
        let (personality, files) =
            tokio::task::spawn_blocking(move || crate::instructions::personality(root))
                .await?
                .map_err(GatewayError::Personality)?;
        Ok(a206_core::PersonalityProposal {
            agent,
            personality,
            files,
        })
    }

    /// Create or update an agent. An update that would leave a project's
    /// grant above the agent's new ceiling is refused until that staffing is
    /// narrowed; the check and the write happen under the state lock, so no
    /// grant can be staffed in between.
    /// A create names the retirement [`Self::check_reused_agent_id`] checked
    /// (`checked`); if the id was deleted again since, the create is refused,
    /// since the vault was not asked about that deletion.
    pub(super) fn save_agent(
        &self,
        draft: a206_core::AgentDraft,
        expected_digest: Option<String>,
        checked: Option<String>,
    ) -> Result<()> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        if expected_digest.is_none() {
            check(
                crate::agents::retired(&agents, &draft.id)? == checked,
                GatewayError::Conflict(
                    "an agent with this ID was deleted while it was being created; try again",
                ),
            )?;
        }
        staffing_fits(&store.state, &draft)?;
        let id = draft.id.clone();
        let created = expected_digest.is_none();
        // A deleted agent's graphs never pass to one created with its id
        // (GRF-010), even if its delete stopped before removing them.
        if created && checked.is_some() {
            forget_graphs(&mut store, &id)?;
        }
        crate::agents::save(&agents, draft, expected_digest.as_deref())?;
        if created {
            crate::agents::unretire(&agents, &id)?;
        }
        // Its conversations lose at once what the new definition withdraws.
        let saved = crate::agents::find(&agents, &id)?;
        let changed = regrant(&mut store.state, &saved);
        if !changed.is_empty() {
            store.persist_all(
                changed
                    .into_iter()
                    .map(|id| EventKind::ThreadChanged { id })
                    .collect(),
            )?;
            drop(store);
            self.policy_changed();
            self.grants_changed()?;
        }
        Ok(())
    }

    /// Before an agent is created with the id of a deleted one, make sure
    /// the vault no longer names that id on any access list or lease, so
    /// the new agent cannot inherit what the user granted the old one
    /// (AUTH-080). Nothing to check without a vault. Returns the retirement
    /// it checked, which [`Self::save_agent`] requires to be the current one.
    pub(super) async fn check_reused_agent_id(&self, id: &str) -> Result<Option<String>> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let Some(retired) = crate::agents::retired(&agents, id)? else {
            return Ok(None);
        };
        let root = self.lock()?.root.clone();
        if a206_broker::vault_path(&root).exists() {
            let pairing = self.pairing()?;
            check(
                !crate::provider::agent_named(&root, pairing.as_ref(), id).await?,
                GatewayError::Conflict(
                    "the vault still names a deleted agent with this ID; take it off with `agent206 vault forget-agent`, or choose another ID",
                ),
            )?;
        }
        Ok(Some(retired))
    }

    /// Whether saving `draft` over the version with `expected_digest` would
    /// be accepted now, checked without writing: before the vault disables
    /// the agent's credentials, so a save refused for its own reasons leaves
    /// them as they were.
    pub(super) fn check_save(
        &self,
        draft: &a206_core::AgentDraft,
        expected_digest: Option<&str>,
    ) -> Result<()> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        crate::agents::checked(draft.clone())?;
        let store = self.lock()?;
        staffing_fits(&store.state, draft)?;
        current_is(&agents, &draft.id, expected_digest)
    }

    /// Whether deleting agent `id` at `expected_digest` would be accepted
    /// now, checked without changing anything: before the vault disables
    /// its credentials and hands them to the user, so a delete refused for
    /// its own reasons leaves them as they were.
    pub(super) fn check_delete(&self, id: &str, expected_digest: &str) -> Result<()> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.lock()?;
        delete_blockers(&store, &agents, id, expected_digest)
    }

    /// Before agent `id` is deleted (`deleting`), or disabled while it was
    /// enabled, disable the credentials it owns (AUTH-095), so no one, the
    /// agent or those it lent to, uses them meanwhile; a deleted agent's
    /// pass to the user. Refused, leaving the agent as
    /// it is, while the vault exists but cannot answer: the vault is
    /// checked first, so a failure never leaves an agent gone with its
    /// credentials still on. Nothing to do without a vault.
    pub(super) async fn disable_owned_credentials(&self, id: &str, deleting: bool) -> Result<()> {
        let root = self.lock()?.root.clone();
        if !a206_broker::vault_path(&root).exists() {
            return Ok(());
        }
        let pairing = self.pairing()?;
        let disabled =
            crate::provider::disable_owned(&root, pairing.as_ref(), id, deleting).await?;
        if !disabled.is_empty() {
            tracing::info!(agent = id, disabled = ?disabled, "disabled the agent's own credentials");
        }
        Ok(())
    }

    /// Whether saving `draft` over the agent's current file disables it.
    /// Re-saving an agent that is already disabled does not, so credentials
    /// the user enabled again meanwhile stay enabled.
    pub(super) fn disables_agent(&self, draft: &a206_core::AgentDraft) -> Result<bool> {
        if !draft.disabled {
            return Ok(false);
        }
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        Ok(match crate::agents::find(&agents, &draft.id) {
            Ok(agent) => !agent.definition.disabled,
            Err(crate::agents::AgentError::Unknown(_)) => false,
            // A file that cannot be read may be an enabled agent's.
            Err(_) => true,
        })
    }

    /// Delete agent `id` if it is the version the user opened and is staffed
    /// on no project. The file is removed under the state lock, so staffing
    /// cannot name it in between. Its conversations are marked deleted
    /// first, so staffing a new agent with the same id never revives them
    /// on the models the deleted one named (AGT-031), and its graphs are
    /// deleted with it (GRF-010). The vault is not
    /// touched: the id stays retired until the vault no longer names it
    /// ([`Self::check_reused_agent_id`]).
    pub(super) fn delete_agent(&self, id: String, expected_digest: String) -> Result<()> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        delete_blockers(&store, &agents, &id, &expected_digest)?;
        let mut changed = vec![];
        for thread in store.state.threads.iter_mut() {
            if let Some(agent) = thread.agent.as_mut().filter(|a| a.id == id && !a.deleted) {
                agent.deleted = true;
                changed.push(thread.id);
            }
        }
        // Its folder grants go with it, so an agent later created with the
        // same id starts without them (FILE-004).
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(
            &mut store.state.settings.folder_grants,
        )
        .into_iter()
        .partition(|grant| {
            matches!(&grant.holder, a206_core::folders::FolderHolder::Agent { id: holder } if *holder == id)
        });
        store.state.settings.folder_grants = kept;
        let mut events: Vec<EventKind> = changed
            .into_iter()
            .map(|id| EventKind::ThreadChanged { id })
            .collect();
        if !removed.is_empty() {
            events.push(EventKind::SettingsChanged);
        }
        // Persisted before the file goes: a failure in between leaves the
        // agent in place with its conversations already stopped and its
        // grants gone, never the reverse.
        store.persist_all(events)?;
        if let Err(error) = crate::agents::delete(&agents, &id, &expected_digest) {
            // Only an agent still there gets its folder grants back (a
            // failure after its file went keeps them gone); still under the
            // state lock, so no agent with its id can take them meanwhile.
            if !removed.is_empty() && crate::agents::find(&agents, &id).is_ok() {
                store.state.settings.folder_grants.extend(removed);
                if let Err(restoring) = store.persist(Some(EventKind::SettingsChanged)) {
                    tracing::error!(error = %restoring, agent = %id, "the folder grants of an agent whose deletion failed could not be saved again");
                }
            }
            return Err(error.into());
        }
        // Its graphs go once it has (GRF-010), so a failed delete keeps
        // them; any a failure here leaves are removed before the id is
        // used again ([`Self::save_agent`]).
        forget_graphs(&mut store, &id)?;
        Ok(())
    }
}

/// Delete agent `id`'s graphs and their runs, publishing each.
fn forget_graphs(store: &mut Store, id: &str) -> Result<()> {
    let owner = a206_core::graphs::GraphOwner::Agent { agent: id.into() };
    let graphs = store.delete_owner_graphs(&owner)?;
    if !graphs.is_empty() {
        store.persist_all(
            graphs
                .into_iter()
                .map(|name| EventKind::GraphChanged {
                    owner: owner.clone(),
                    name,
                })
                .collect(),
        )?;
    }
    Ok(())
}

/// A new conversation of `agent` on `project`, not yet stored: staffed
/// there, enabled, with its models and its staffing's authority.
pub(super) fn agent_thread(
    state: &Snapshot,
    agents: &std::path::Path,
    project: Id,
    agent: &str,
    title: String,
) -> Result<Thread> {
    check(
        !title.trim().is_empty() && title.len() <= 512,
        GatewayError::Invalid("thread title must be 1–512 bytes"),
    )?;
    let staffing = state
        .staffing
        .iter()
        .find(|s| s.project == project && s.agent == agent)
        .cloned()
        .ok_or(GatewayError::Denied(
            "this agent is not staffed on that project",
        ))?;
    let definition: Agent = crate::agents::find(agents, agent)?;
    check(
        !definition.definition.disabled,
        GatewayError::Denied("this agent is disabled"),
    )?;
    // The conversation runs in its agent's function (AGT-010).
    let mode = definition.definition.function.mode();
    // The models the definition names, each listed by exactly one fresh
    // catalog; one that is not is refused rather than replaced.
    let model = definition
        .definition
        .model
        .as_ref()
        .map(|m| resolve(&state.catalogs, &state.settings.providers, super::now(), m))
        .transpose()?;
    let mut helpers = definition
        .definition
        .helper_models
        .iter()
        .map(|m| resolve(&state.catalogs, &state.settings.providers, super::now(), m))
        .collect::<Result<std::collections::BTreeSet<_>>>()?;
    let mut thread = super::threads::new_thread(title, mode);
    thread.project = Some(project);
    thread.agent = Some(Box::new(ThreadAgent::from(&definition)));
    thread.grant.models = helpers.clone();
    thread.grant.models.extend(model.clone());
    // Every agent may start helpers (RUN-058); without helper models of its
    // own they use its model, which the user already chose for it. Set
    // once: a model the user removes later stays removed. An agent with no
    // model yet gets its default at its first run after the user picks one.
    if definition.starts_helpers() {
        if helpers.is_empty() {
            helpers.extend(model.clone());
        }
        thread.helper_models_set = !helpers.is_empty();
    }
    thread.subagent_models = helpers;
    thread.effort = model.as_ref().and_then(|key| {
        super::offered_effort(
            &state.catalogs,
            key,
            definition.definition.effort.as_deref(),
        )
    });
    thread.model = model;
    apply(&mut thread, &staffing, &definition);
    Ok(thread)
}

/// Give `thread`, an agent's conversation, the agent as `fresh`, a new
/// conversation of it, has it now: its definition, mode, models and the
/// authority its staffing gives. The messages stay (AGT-006).
pub(super) fn take_agent(thread: &mut Thread, fresh: Thread) {
    thread.agent = fresh.agent;
    thread.mode = fresh.mode;
    // A new model starts at the agent's effort for it; the same model keeps
    // whatever effort the conversation chose.
    if thread.model != fresh.model {
        super::switch_model(thread, fresh.model);
        thread.effort = fresh.effort;
    }
    thread.subagent_models = fresh.subagent_models;
    thread.grant = fresh.grant;
    thread.tool_permissions = fresh.tool_permissions;
    thread.agent_tool_permissions = fresh.agent_tool_permissions;
    thread.tool_budget = fresh.tool_budget;
    thread.named_tools = fresh.named_tools;
    thread.helper_models_set = fresh.helper_models_set;
}

/// Whether `draft`'s ceiling still covers every grant it is staffed with.
fn staffing_fits(state: &Snapshot, draft: &a206_core::AgentDraft) -> Result<()> {
    let ceiling = draft.function.ceiling();
    let ceiling: std::collections::BTreeSet<_> = match &draft.capabilities {
        Some(own) => ceiling.intersection(own).copied().collect(),
        None => ceiling,
    };
    check(
        state
            .staffing
            .iter()
            .filter(|s| s.agent == draft.id)
            .flat_map(|s| s.capabilities.iter())
            // A staffing's grant beyond its project counts for nothing.
            .filter(|c| c.toward_project())
            .all(|c| ceiling.contains(c)),
        GatewayError::Conflict(
            "narrow this agent's grants on its projects before narrowing the agent",
        ),
    )
}

/// Refuse unless agent `id`'s file is the version with `expected` digest;
/// a create (`None`) is checked when it writes.
fn current_is(agents: &std::path::Path, id: &str, expected: Option<&str>) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let current = crate::agent_profiles::source(agents, id, a206_core::agents::MAX_FILE)
        .map_err(crate::agents::AgentError::from)?
        .ok_or_else(|| crate::agents::AgentError::Unknown(id.to_owned()))?;
    if current.digest != expected {
        return Err(
            crate::agents::AgentError::from(crate::agent_profiles::ProfileError::Conflict).into(),
        );
    }
    Ok(())
}

/// Why agent `id` at `expected_digest` cannot be deleted now, if anything.
fn delete_blockers(
    store: &super::Store,
    agents: &std::path::Path,
    id: &str,
    expected_digest: &str,
) -> Result<()> {
    check(
        !store.state.staffing.iter().any(|s| s.agent == id),
        GatewayError::Conflict(
            "remove the agent from every project it is staffed on before deleting it",
        ),
    )?;
    // An agent's open tickets would pass to a later agent with its id.
    check(
        store
            .open_tickets_of(&a206_core::tickets::Party::Agent(id.to_owned()))?
            .is_empty(),
        GatewayError::Conflict("close or reassign the agent's open tickets before deleting it"),
    )?;
    // So would the requester's place on the open tickets it opened.
    check(
        store.open_tickets_requested_by(id)? == 0,
        GatewayError::Conflict(
            "close or cancel the open tickets the agent opened before deleting it",
        ),
    )?;
    // A trigger targeting it, or added by it, would pass to a later agent
    // with its id: fire for it, or be its to remove (TRG-061).
    check(
        !store.triggers(None)?.iter().any(|trigger| {
            trigger.agent == id
                || trigger.author == a206_core::triggers::TriggerAuthor::Agent(id.to_owned())
        }),
        GatewayError::Conflict("remove the triggers that target the agent before deleting it"),
    )?;
    // Checked before anything changes, so a stale digest marks nothing.
    // The file's identity, not a successful parse: an unusable agent
    // file can still be deleted.
    current_is(agents, id, Some(expected_digest))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{AgentModel, Catalog, ErrorKind, ModelInfo, ModelKey, ProviderConfig};

    #[test]
    fn helper_models_are_set_from_the_agent_once() {
        let dir = tempfile::tempdir().unwrap();
        let draft = |helper_models: Vec<AgentModel>| a206_core::AgentDraft {
            id: "c".into(),
            name: "C".into(),
            role: "c".into(),
            personality: None,
            function: a206_core::Function::Chat,
            instructions: String::new(),
            model: None,
            helper_models,
            capabilities: None,
            everywhere: Default::default(),
            tool_permissions: Default::default(),
            routes: vec![],
            reviewers: vec![],
            skills: vec![],
            max_active: 1,
            effort: None,
            accepts_from: vec![],
            avatar: None,
            disabled: false,
        };
        let saved = crate::agents::save(dir.path(), draft(vec![]), None).unwrap();
        let own = ModelKey {
            provider: Id::new_v4(),
            model: "own".into(),
        };
        // Started while helpers were off: nothing set yet.
        let mut thread = Thread::new("t".into(), a206_core::Mode::Chat);
        thread.agent = Some(Box::new(ThreadAgent::from(&saved)));
        thread.model = Some(own.clone());
        set_helper_models_once(&mut thread, dir.path());
        assert!(thread.subagent_models.is_empty() && !thread.helper_models_set);
        thread
            .grant
            .capabilities
            .insert(a206_core::Capability::SpawnAgent);
        // No model chosen yet: it waits for one.
        thread.model = None;
        set_helper_models_once(&mut thread, dir.path());
        assert!(thread.subagent_models.is_empty() && !thread.helper_models_set);
        // Turned on with a model, its next run sets it for its helpers.
        thread.model = Some(own.clone());
        set_helper_models_once(&mut thread, dir.path());
        assert_eq!(thread.subagent_models, [own.clone()].into());
        assert!(thread.grant.models.contains(&own) && thread.helper_models_set);
        // A model the user removes stays removed (no second default).
        thread.subagent_models.clear();
        set_helper_models_once(&mut thread, dir.path());
        assert!(thread.subagent_models.is_empty());
        // An agent naming helper models leaves them to the user.
        let named = AgentModel {
            model: "named".into(),
            connection: None,
        };
        crate::agents::save(dir.path(), draft(vec![named]), Some(&saved.digest)).unwrap();
        thread.helper_models_set = false;
        set_helper_models_once(&mut thread, dir.path());
        assert!(thread.subagent_models.is_empty() && thread.helper_models_set);
    }

    #[test]
    fn agent_conversations_narrow_at_once_and_widen_only_when_they_run() {
        use a206_core::Capability::{Network, ReadWorkspace, SpawnAgent, Web};
        let dir = tempfile::tempdir().unwrap();
        let draft = |everywhere: &[a206_core::Capability]| a206_core::AgentDraft {
            id: "r".into(),
            name: "R".into(),
            role: "r".into(),
            personality: None,
            function: a206_core::Function::Research,
            instructions: String::new(),
            model: None,
            helper_models: vec![],
            capabilities: None,
            everywhere: everywhere.iter().copied().collect(),
            tool_permissions: Default::default(),
            routes: vec![],
            reviewers: vec![],
            skills: vec![],
            max_active: 1,
            effort: None,
            accepts_from: vec![],
            avatar: None,
            disabled: false,
        };
        let saved = crate::agents::save(dir.path(), draft(&[]), None).unwrap();
        let project = Id::new_v4();
        let state_dir = tempfile::tempdir().unwrap();
        let mut state = super::super::Gateway::open(state_dir.path())
            .unwrap()
            .snapshot()
            .unwrap();
        state.threads.clear();
        // An older record granted the network on the project.
        state.staffing.push(Staffing {
            agent: "r".into(),
            project,
            capabilities: [ReadWorkspace, Network].into(),
            tool_permissions: Default::default(),
            budget: ToolBudget::default(),
            daily_tokens: None,
            default: true,
        });
        let mut thread = Thread::new("t".into(), a206_core::Mode::Research);
        thread.project = Some(project);
        thread.agent = Some(Box::new(ThreadAgent::from(&saved)));
        thread.grant.capabilities = [ReadWorkspace, Network].into();
        let id = thread.id;
        // A conversation without an agent is left alone.
        let mut plain = Thread::new("p".into(), a206_core::Mode::Research);
        plain.grant.capabilities = [Network].into();
        state.threads.extend([thread, plain]);
        let grant = |state: &Snapshot, id| state.thread(id).unwrap().grant.capabilities.clone();

        // At open, the network the project granted goes.
        assert_eq!(narrow_agent_conversations(&mut state, dir.path()), [id]);
        assert_eq!(grant(&state, id), [ReadWorkspace].into());
        assert_eq!(grant(&state, state.threads[1].id), [Network].into());
        assert!(narrow_agent_conversations(&mut state, dir.path()).is_empty());

        // Granted on the agent, the network waits for the next run.
        let saved =
            crate::agents::save(dir.path(), draft(&[Network]), Some(&saved.digest)).unwrap();
        assert!(regrant(&mut state, &saved).is_empty());
        assert_eq!(grant(&state, id), [ReadWorkspace].into());
        // Starting helpers comes with it: every agent may (RUN-058); and
        // the network carries the web (D-24).
        let held = grant_for_run(&state, dir.path(), state.thread(id).unwrap()).unwrap();
        assert_eq!(held.0, [ReadWorkspace, Network, Web, SpawnAgent].into());
        assert_eq!(grant(&state, id), [ReadWorkspace].into());
        swap_grant(&mut state.threads[0], held);
        assert_eq!(
            grant(&state, id),
            [ReadWorkspace, Network, Web, SpawnAgent].into()
        );
        // Withdrawn, it goes at once.
        let saved = crate::agents::save(dir.path(), draft(&[]), Some(&saved.digest)).unwrap();
        assert_eq!(regrant(&mut state, &saved), [id]);
        assert_eq!(grant(&state, id), [ReadWorkspace, SpawnAgent].into());
        // Its tool settings tighten at once and loosen from the next run.
        let tools = |state: &Snapshot| state.thread(id).unwrap().agent_tool_permissions.clone();
        let mut strict = draft(&[]);
        strict.tool_permissions = [("t".to_owned(), a206_core::ToolPermission::Deny)].into();
        let saved = crate::agents::save(dir.path(), strict, Some(&saved.digest)).unwrap();
        assert_eq!(regrant(&mut state, &saved), [id]);
        assert_eq!(tools(&state), saved.definition.tool_permissions);
        let mut loose = draft(&[]);
        loose.tool_permissions = [("t".to_owned(), a206_core::ToolPermission::Allow)].into();
        let strict_tools = saved.definition.tool_permissions.clone();
        let saved = crate::agents::save(dir.path(), loose, Some(&saved.digest)).unwrap();
        assert!(regrant(&mut state, &saved).is_empty());
        assert_eq!(tools(&state), strict_tools);
        let held = grant_for_run(&state, dir.path(), state.thread(id).unwrap()).unwrap();
        assert_eq!(tools(&state), strict_tools);
        swap_grant(&mut state.threads[0], held);
        assert_eq!(tools(&state), saved.definition.tool_permissions);
        // Unstaffed, it holds nothing.
        state.staffing.clear();
        assert_eq!(narrow_agent_conversations(&mut state, dir.path()), [id]);
        assert!(grant(&state, id).is_empty());
    }

    #[test]
    fn agent_tool_settings_tighten_at_once_and_never_loosen_before_a_run() {
        use a206_core::ToolPermission::*;
        let map = |pairs: &[(&str, a206_core::ToolPermission)]| {
            pairs
                .iter()
                .map(|(t, p)| ((*t).to_owned(), *p))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let current = map(&[
            ("allowed", Allow),
            ("asked", Ask),
            ("denied", Deny),
            ("kept", Allow),
            ("loosened", Ask),
        ]);
        let next = map(&[
            ("kept", Allow),
            ("loosened", Allow),
            ("new_allow", Allow),
            ("new_ask", Ask),
            ("new_deny", Deny),
        ]);
        assert_eq!(
            tighten(&current, &next),
            map(&[
                // Removed: an Allow falls back to the tool's default, no
                // looser; an Ask or a Deny waits for the next run.
                ("asked", Ask),
                ("denied", Deny),
                ("kept", Allow),
                ("loosened", Ask),
                // New: a denial or an ask binds at once, an Allow waits.
                ("new_ask", Ask),
                ("new_deny", Deny),
            ])
        );
        assert_eq!(tighten(&next, &next), next);
    }

    #[test]
    fn a_day_is_the_date_in_the_users_zone() {
        // 2026-12-12 23:30 UTC is still the 12th in New York and already
        // the 13th in Tokyo.
        let at = 1_797_118_200;
        let zone = |name| jiff::tz::TimeZone::get(name).unwrap();
        assert_eq!(day_of(at, &jiff::tz::TimeZone::UTC), "2026-12-12");
        assert_eq!(day_of(at, &zone("America/New_York")), "2026-12-12");
        assert_eq!(day_of(at, &zone("Asia/Tokyo")), "2026-12-13");
        assert_eq!(day_of(at + 1800, &jiff::tz::TimeZone::UTC), "2026-12-13");
    }

    fn provider(label: &str) -> ProviderConfig {
        ProviderConfig {
            id: Id::new_v4(),
            label: label.into(),
            base_url: String::new(),
            credential: None,
            api: Default::default(),
            shared: false,
        }
    }
    fn catalog(provider: Id, model: &str, expires_at: u64) -> Catalog {
        Catalog {
            provider,
            source: String::new(),
            fetched_at: 0,
            expires_at,
            models: vec![ModelInfo {
                key: ModelKey {
                    provider,
                    model: model.into(),
                },
                name: model.into(),
                context_limit: None,
                output_limit: None,
                input_cost_per_token: None,
                output_cost_per_token: None,
                reasoning: None,
                reasoning_efforts: vec![],
                reasoning_object: false,
                image_input: None,
            }],
            balance: None,
            balance_currency: None,
            token_balance: None,
        }
    }
    fn kind(result: Result<ModelKey>) -> Option<ErrorKind> {
        result
            .err()
            .and_then(|e| crate::error::Classified::kind(&e))
    }

    #[test]
    fn taking_an_agent_on_another_model_drops_the_old_models_settings() {
        let key = |model: &str| ModelKey {
            provider: Id::new_v4(),
            model: model.into(),
        };
        let mut thread = Thread::new("kept".into(), a206_core::Mode::Code);
        thread.model = Some(key("old"));
        thread.effort = Some("high".into());
        let usage = a206_core::Usage {
            input_tokens: Some(1),
            output_tokens: None,
            cost: None,
        };
        thread.usage = Some(usage.clone());
        thread.run_usage = Some(usage);
        // The same model keeps them.
        let mut fresh = Thread::new("fresh".into(), a206_core::Mode::Code);
        fresh.model = thread.model.clone();
        take_agent(&mut thread, fresh);
        assert!(thread.effort.is_some() && thread.usage.is_some());
        let mut fresh = Thread::new("fresh".into(), a206_core::Mode::Code);
        fresh.model = Some(key("new"));
        take_agent(&mut thread, fresh.clone());
        assert_eq!(thread.model, fresh.model);
        assert!(thread.effort.is_none() && thread.usage.is_none() && thread.run_usage.is_none());
        // A new model takes the agent's effort for it (RUN-094), and the same
        // model keeps the one the conversation chose.
        thread.effort = Some("high".into());
        let mut fresh = Thread::new("fresh".into(), a206_core::Mode::Code);
        fresh.model = Some(key("newer"));
        fresh.effort = Some("low".into());
        take_agent(&mut thread, fresh.clone());
        assert_eq!(thread.effort.as_deref(), Some("low"));
        thread.effort = Some("high".into());
        take_agent(&mut thread, fresh);
        assert_eq!(thread.effort.as_deref(), Some("high"));
    }

    #[test]
    fn an_agents_effort_applies_only_where_its_model_offers_it() {
        let provider = Id::new_v4();
        let mut listing = catalog(provider, "m", 1);
        listing.models[0].reasoning_efforts = vec!["low".into(), "high".into()];
        let key = listing.models[0].key.clone();
        let catalogs = [listing];
        assert_eq!(
            super::super::offered_effort(&catalogs, &key, Some("high")).as_deref(),
            Some("high")
        );
        assert!(super::super::offered_effort(&catalogs, &key, Some("max")).is_none());
        assert!(super::super::offered_effort(&catalogs, &key, None).is_none());
        let other = ModelKey {
            provider,
            model: "other".into(),
        };
        assert!(super::super::offered_effort(&catalogs, &other, Some("high")).is_none());
    }

    #[test]
    fn an_expired_listing_still_makes_a_model_ambiguous() {
        let model = Id::new_v4().to_string();
        let (work, personal) = (provider("work"), provider("personal"));
        let now = 1_000;
        let named = |connection: Option<&str>| AgentModel {
            model: model.clone(),
            connection: connection.map(str::to_owned),
        };
        // Work's listing expired, Personal's is fresh: still two matches,
        // which is the user's to settle, not a refresh's.
        let catalogs = [
            catalog(work.id, &model, now - 1),
            catalog(personal.id, &model, now + 1),
        ];
        let providers = [work.clone(), personal.clone()];
        let ambiguous = resolve(&catalogs, &providers, now, &named(None));
        assert!(
            matches!(ambiguous, Err(GatewayError::Conflict(_))),
            "{ambiguous:?}"
        );
        // Naming the connection picks it, if its listing is fresh.
        let picked = resolve(&catalogs, &providers, now, &named(Some("personal"))).unwrap();
        assert_eq!(picked.provider, personal.id);
        // Only an expired listing: a refresh lists it again.
        let expired = resolve(&catalogs, &providers, now, &named(Some("work")));
        assert!(
            matches!(expired, Err(GatewayError::CatalogExpired)),
            "{expired:?}"
        );
        assert_eq!(kind(expired), Some(ErrorKind::Conflict));
        // A catalog of a connection no longer configured does not count.
        let picked = resolve(&catalogs, &providers[1..], now, &named(None)).unwrap();
        assert_eq!(picked.provider, personal.id);
        // Unlisted anywhere.
        let other = AgentModel {
            model: Id::new_v4().to_string(),
            connection: None,
        };
        let unlisted = resolve(&catalogs, &providers, now, &other);
        assert!(
            matches!(unlisted, Err(GatewayError::Conflict(_))),
            "{unlisted:?}"
        );
    }
}
