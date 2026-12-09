//! Staffing: the authority the user gives an agent on one project (AGT-030).
//!
//! A record names the agent and the project, the capabilities granted there
//! (never above the agent's ceiling), its tool settings, its run budget and
//! an optional daily token budget. Only the user's typed commands change
//! staffing; each change names the record it replaces, so two clients cannot
//! overwrite each other's edits. Each staffed project has exactly one
//! default agent (AGT-032).
use super::{Gateway, GatewayError, Result, check};
use a206_core::{EventKind, Reply, Staffing, ToolBudget, agents::MAX_STAFFED_TOOLS};

/// Most agents staffed on one project.
pub(crate) const MAX_PER_PROJECT: usize = 64;

impl Gateway {
    pub(super) fn set_staffing(
        &self,
        mut staffing: Staffing,
        expected: Option<Staffing>,
    ) -> Result<Reply> {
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
        match current {
            Some(i) => store.state.staffing[i] = staffing,
            None => store.state.staffing.push(staffing),
        }
        store.persist(Some(EventKind::ProjectChanged { id: project }))?;
        drop(store);
        self.policy_changed();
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
        store.persist(Some(EventKind::ProjectChanged {
            id: expected.project,
        }))?;
        drop(store);
        self.policy_changed();
        Ok(Reply::Ok)
    }

    /// Create or update an agent. An update that would leave a project's
    /// grant above the agent's new ceiling is refused until that staffing is
    /// narrowed; the check and the write happen under the state lock, so no
    /// grant can be staffed in between.
    pub(super) fn save_agent(
        &self,
        draft: a206_core::AgentDraft,
        expected_digest: Option<String>,
    ) -> Result<()> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.lock()?;
        let ceiling = draft.function.ceiling();
        let ceiling: std::collections::BTreeSet<_> = match &draft.capabilities {
            Some(own) => ceiling.intersection(own).copied().collect(),
            None => ceiling,
        };
        check(
            store
                .state
                .staffing
                .iter()
                .filter(|s| s.agent == draft.id)
                .all(|s| s.capabilities.is_subset(&ceiling)),
            GatewayError::Conflict(
                "narrow this agent's grants on its projects before narrowing the agent",
            ),
        )?;
        crate::agents::save(&agents, draft, expected_digest.as_deref())?;
        Ok(())
    }

    /// Delete agent `id` if it is the version the user opened and is staffed
    /// on no project. The file is removed under the state lock, so staffing
    /// cannot name it in between.
    pub(super) fn delete_agent(&self, id: String, expected_digest: String) -> Result<()> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.lock()?;
        check(
            !store.state.staffing.iter().any(|s| s.agent == id),
            GatewayError::Conflict(
                "remove the agent from every project it is staffed on before deleting it",
            ),
        )?;
        crate::agents::delete(&agents, &id, &expected_digest)?;
        Ok(())
    }
}
