//! The gateway as an agent's ticket tools reach it (docs/spec/tickets.md,
//! "Agent tools"). Each call is checked against the gateway's state when it
//! is made, not against what the model was told (TKT-060): the calling
//! agent must still be its conversation's agent, enabled and staffed on the
//! conversation's project, and the ticket must be of that project. What an
//! agent may change is decided by its place on the ticket as it is written
//! ([`agent_may`]).
use super::{Gateway, GatewayError, Result, check, tickets::Changer};
use crate::store::Store;
use a206_core::{
    Id,
    tickets::{
        Party, Requester, StatusChange, Ticket, TicketChange, TicketEdit, TicketPage, TicketQuery,
        TicketStatus, TicketView,
    },
};
use std::collections::BTreeSet;

/// How far up a helper's ancestors the agent's conversation is looked for;
/// helpers nest far less deep than this.
const MAX_ANCESTORS: usize = 64;

/// The gateway, as the ticket tools reach it.
#[derive(Clone)]
pub struct TicketDesk {
    /// The gateway without its tool hosts, so holding it forms no cycle.
    base: Gateway,
}
impl Gateway {
    pub fn ticket_desk(&self) -> TicketDesk {
        let mut base = self.clone();
        base.tool_hosts = Default::default();
        base.delegation = Default::default();
        TicketDesk { base }
    }
}

/// What `ticket_list` asks for, in the caller's project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeskQuery {
    /// Empty: open tickets only.
    pub statuses: BTreeSet<TicketStatus>,
    pub assignee: Option<Party>,
    pub owner: Option<Party>,
    /// A ticket's key or ID.
    pub parent: Option<String>,
    pub text: Option<String>,
    pub before: Option<u64>,
    pub limit: u32,
}

/// The fields `ticket_update` changes; the rest stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeskEdit {
    pub title: Option<String>,
    pub brief: Option<String>,
    pub priority: Option<a206_core::tickets::TicketPriority>,
    pub links: Option<Vec<a206_core::tickets::Link>>,
}

impl TicketDesk {
    /// A page of the tickets of the caller's project.
    pub fn list(&self, conversation: Id, agent: &str, query: DeskQuery) -> Result<TicketPage> {
        let project = {
            let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
            let store = self.base.lock()?;
            caller_project(&store, &agents, agent, conversation)?
        };
        let parent = query
            .parent
            .as_deref()
            .map(|parent| self.find(project, parent))
            .transpose()?;
        self.base.tickets(TicketQuery {
            project,
            statuses: query.statuses,
            assignee: query.assignee,
            owner: query.owner,
            parent,
            text: query.text,
            before: query.before,
            limit: query.limit,
        })
    }

    /// One ticket of the caller's project, by its key or ID.
    pub fn get(&self, conversation: Id, agent: &str, ticket: &str) -> Result<TicketView> {
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.base.lock()?;
        let project = caller_project(&store, &agents, agent, conversation)?;
        let id = find_in(&store, project, ticket)?;
        super::tickets::view(&store, super::tickets::stored(&store, id)?.ticket)
    }

    /// Make `change` to a ticket of the caller's project as the agent.
    pub async fn change(
        &self,
        conversation: Id,
        agent: &str,
        ticket: &str,
        revision: Option<u64>,
        change: TicketChange,
    ) -> Result<TicketView> {
        let id = self.find_for(conversation, agent, ticket)?;
        let by = Changer::Agent {
            agent: agent.to_owned(),
            conversation,
        };
        self.base.change_ticket_as(&by, id, revision, change).await
    }

    /// Change the title, brief, priority or links of a ticket as the agent,
    /// keeping its other content as of `revision`. A ticket changed since
    /// that revision is refused when the edit is written.
    pub async fn edit(
        &self,
        conversation: Id,
        agent: &str,
        ticket: &str,
        revision: u64,
        edit: DeskEdit,
    ) -> Result<TicketView> {
        let id = self.find_for(conversation, agent, ticket)?;
        let current = super::tickets::stored(&*self.base.lock()?, id)?.ticket;
        let whole = TicketEdit {
            title: edit.title.unwrap_or(current.title),
            brief: edit.brief.unwrap_or(current.brief),
            priority: edit.priority.unwrap_or(current.priority),
            parent: current.parent,
            depends_on: current.depends_on,
            links: edit.links.unwrap_or(current.links),
        };
        let by = Changer::Agent {
            agent: agent.to_owned(),
            conversation,
        };
        self.base
            .change_ticket_as(&by, id, Some(revision), TicketChange::Edit(whole))
            .await
    }

    /// A ticket's ID, by its key or ID, in the caller's project. Checked
    /// again when the change is written.
    pub fn find_ticket(&self, conversation: Id, agent: &str, ticket: &str) -> Result<Id> {
        self.find_for(conversation, agent, ticket)
    }

    fn find_for(&self, conversation: Id, agent: &str, ticket: &str) -> Result<Id> {
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.base.lock()?;
        let project = caller_project(&store, &agents, agent, conversation)?;
        find_in(&store, project, ticket)
    }

    fn find(&self, project: Id, ticket: &str) -> Result<Id> {
        find_in(&*self.base.lock()?, project, ticket)
    }
}

/// A ticket of `project` by its key (`API-12`, any case) or ID.
fn find_in(store: &Store, project: Id, ticket: &str) -> Result<Id> {
    const MISSING: GatewayError = GatewayError::NotFound("ticket: no such ticket in this project");
    let ticket = ticket.trim();
    let found = if let Ok(id) = ticket.parse::<Id>() {
        store.ticket(id)?
    } else {
        let number = ticket
            .rsplit_once('-')
            .and_then(|(_, n)| n.parse::<u64>().ok())
            .ok_or(MISSING)?;
        store
            .ticket_numbered(project, number)?
            .filter(|t| t.ticket.key.eq_ignore_ascii_case(ticket))
    };
    found
        .filter(|t| t.ticket.project == project)
        .map(|t| t.ticket.id)
        .ok_or(MISSING)
}

/// The project whose tickets `agent` reaches from `conversation`: the
/// project of the conversation that `agent` holds, the conversation itself
/// or, for a helper, its nearest ancestor with an agent. Refused unless
/// that agent is `agent`, not deleted, enabled and staffed on the project.
pub(super) fn caller_project(
    store: &Store,
    agents: &std::path::Path,
    agent: &str,
    conversation: Id,
) -> Result<Id> {
    const NOT_AN_AGENT: GatewayError =
        GatewayError::Denied("ticket tools work only in an agent's conversation in a project");
    let mut current = Some(conversation);
    let mut holder = None;
    for _ in 0..MAX_ANCESTORS {
        let Some(id) = current else { break };
        let thread = store.thread(id).map_err(|_| NOT_AN_AGENT)?;
        if thread.agent.is_some() {
            holder = Some(thread);
            break;
        }
        current = thread.parent;
    }
    let thread = holder.ok_or(NOT_AN_AGENT)?;
    let held = thread.agent.as_ref().ok_or(NOT_AN_AGENT)?;
    check(held.id == agent && !held.deleted, NOT_AN_AGENT)?;
    let project = thread.project.ok_or(NOT_AN_AGENT)?;
    // Staffing, disabling and deletion are read under the state lock, as
    // run admission reads them (AGT-007, AGT-033).
    super::staffing::check_staffed(&store.state, thread, agents)?;
    Ok(project)
}

/// Whether `agent` may make `change` to `ticket` as it stands (the "who
/// may" column of the agent tools). Status moves the user makes, such as
/// reopening or reassigning, are not an agent's.
pub(super) fn agent_may(ticket: &Ticket, agent: &str, change: &TicketChange) -> Result<()> {
    let me = Party::Agent(agent.to_owned());
    let owner = ticket.owner == me;
    let assignee = ticket.assignee == me;
    let requester = ticket.requester == Requester::Agent(agent.to_owned());
    let (allowed, refusal) = match change {
        TicketChange::Comment(_) => (
            owner || assignee || requester,
            "only the ticket's owner, assignee or requester comments on it",
        ),
        TicketChange::Edit(edit) => {
            check(
                edit.parent == ticket.parent && edit.depends_on == ticket.depends_on,
                GatewayError::Denied(
                    "an agent changes a ticket's title, brief, priority and links only",
                ),
            )?;
            (
                owner || requester,
                "only the ticket's owner or requester changes it",
            )
        }
        TicketChange::AddCriterion(_) => (
            owner || requester,
            "only the ticket's owner or requester adds criteria",
        ),
        TicketChange::Check { .. } => (owner, "only the ticket's owner checks its criteria"),
        TicketChange::Status(StatusChange::Wait(_)) => (
            owner && assignee && ticket.status == TicketStatus::Active,
            "only the ticket's owner, while it works the ticket, moves it to Waiting",
        ),
        TicketChange::Status(StatusChange::Done) => (
            owner && assignee && ticket.status == TicketStatus::Active,
            "only the ticket's owner, while it works the ticket, closes it as Done",
        ),
        TicketChange::Status(StatusChange::Cancel { .. }) => (
            owner || requester,
            "only the ticket's owner or requester cancels it",
        ),
        TicketChange::Assign { .. }
        | TicketChange::RemoveCriterion(_)
        | TicketChange::Status(
            StatusChange::Backlog | StatusChange::Ready | StatusChange::Reopen,
        ) => (false, "only the user makes that change"),
    };
    check(allowed, GatewayError::Denied(refusal))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::tickets::{TicketKind, TicketPriority, WaitingOn};
    use std::collections::BTreeMap;

    fn ticket(owner: &str, assignee: &str, requester: Requester, status: TicketStatus) -> Ticket {
        Ticket {
            id: Id::new_v4(),
            key: "API-1".into(),
            project: Id::new_v4(),
            kind: TicketKind::Task,
            title: "t".into(),
            brief: String::new(),
            acceptance: vec![],
            next_criterion: 1,
            status,
            waiting: None,
            priority: TicketPriority::Normal,
            owner: Party::Agent(owner.into()),
            assignee: Party::Agent(assignee.into()),
            requester,
            parent: None,
            depends_on: BTreeSet::new(),
            links: vec![],
            conversations: BTreeMap::new(),
            last_held: None,
            opened_at: 0,
            status_since: 0,
            revision: 1,
        }
    }

    #[test]
    fn each_tool_is_for_its_place_on_the_ticket() {
        let comment = TicketChange::Comment("note".into());
        let wait = TicketChange::Status(StatusChange::Wait(WaitingOn::User));
        let done = TicketChange::Status(StatusChange::Done);
        let cancel = TicketChange::Status(StatusChange::Cancel {
            reason: "not needed".into(),
        });
        let check_one = TicketChange::Check {
            criterion: 1,
            evidence: "ran it".into(),
        };
        let add = TicketChange::AddCriterion("works".into());
        let active = ticket(
            "coder",
            "coder",
            Requester::Agent("lead".into()),
            TicketStatus::Active,
        );
        // The owner working it may do all of these.
        for change in [&comment, &wait, &done, &cancel, &check_one, &add] {
            assert!(agent_may(&active, "coder", change).is_ok(), "{change:?}");
        }
        // The requester comments, adds criteria and cancels, nothing else.
        for change in [&comment, &cancel, &add] {
            assert!(agent_may(&active, "lead", change).is_ok(), "{change:?}");
        }
        for change in [&wait, &done, &check_one] {
            assert!(agent_may(&active, "lead", change).is_err(), "{change:?}");
        }
        // Another agent does nothing.
        for change in [&comment, &wait, &done, &cancel, &check_one, &add] {
            assert!(agent_may(&active, "other", change).is_err(), "{change:?}");
        }
        // Not working it, the owner neither waits nor closes it as Done.
        let review = ticket("coder", "reviewer", Requester::User, TicketStatus::Review);
        assert!(agent_may(&review, "coder", &done).is_err());
        assert!(agent_may(&review, "coder", &wait).is_err());
        // The assignee comments.
        assert!(agent_may(&review, "reviewer", &comment).is_ok());
        // The user's own moves are never an agent's.
        for change in [
            TicketChange::Status(StatusChange::Reopen),
            TicketChange::Status(StatusChange::Ready),
            TicketChange::RemoveCriterion(1),
            TicketChange::Assign {
                to: Party::Agent("lead".into()),
            },
        ] {
            assert!(agent_may(&active, "coder", &change).is_err(), "{change:?}");
        }
    }

    #[test]
    fn an_agent_edits_no_relations() {
        let t = ticket("coder", "coder", Requester::User, TicketStatus::Active);
        let mut edit = TicketEdit {
            title: "new".into(),
            brief: t.brief.clone(),
            priority: t.priority,
            parent: t.parent,
            depends_on: t.depends_on.clone(),
            links: t.links.clone(),
        };
        assert!(agent_may(&t, "coder", &TicketChange::Edit(edit.clone())).is_ok());
        edit.parent = Some(Id::new_v4());
        assert!(agent_may(&t, "coder", &TicketChange::Edit(edit)).is_err());
    }
}
