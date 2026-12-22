//! Tickets: work orders that assign an agent, or the user, to a piece of a
//! project's work (docs/spec/tickets.md).
//!
//! Every change goes through [`Gateway::change_ticket`] or
//! [`Gateway::open_ticket`], which check it against the stored ticket under
//! the state lock, append its history and publish it in one transaction. The
//! user's commands act as [`Actor::User`]; the gateway's own moves, such as
//! returning a ticket to Ready when what it waited on closed, act as
//! [`Actor::Gateway`].
use super::{Gateway, GatewayError, Result, check};
use crate::{
    provider::now,
    store::{Store, StoredTicket, TicketWrite},
};
use a206_core::tickets::Verdict;
use a206_core::{
    Id,
    tickets::{
        Actor, AgentBlock, AgentQueue, Arrival, Criterion, CriterionCheck, LastHeld, Link,
        MAX_AGENT_ID, MAX_BRIEF, MAX_COMMENT, MAX_CRITERIA, MAX_CRITERION, MAX_DEPENDS_ON,
        MAX_DEPTH, MAX_EVIDENCE, MAX_HANDOFFS, MAX_LINK, MAX_LINKS, MAX_OPEN_PER_PROJECT,
        MAX_OPENED_BY_AGENT, MAX_OPENED_PER_RUN, MAX_PAGE, MAX_REASON, MAX_TITLE, Party,
        RECENTLY_CLOSED, Requester, StatusChange, Ticket, TicketChange, TicketDraft, TicketEdit,
        TicketEntry, TicketEvent, TicketField, TicketHistory, TicketKind, TicketPage, TicketQuery,
        TicketStatus, TicketSummary, TicketTrail, TicketView, WaitingOn, WaitingTicket, key_prefix,
    },
};
use std::collections::{BTreeMap, BTreeSet};

/// Who changes a ticket.
pub(super) enum Changer {
    User,
    /// An agent's tool call in `conversation`, its own or a helper's under
    /// it.
    Agent {
        agent: String,
        conversation: Id,
    },
    /// A trigger's firing (TRG-071), recorded as the gateway's.
    Trigger(Id),
}

/// A project's tickets by id, as summaries.
pub(super) type Map = BTreeMap<Id, TicketSummary>;

/// History entries a ticket view carries.
const RECENT: u32 = 20;
/// Longest text a ticket list is filtered by.
pub(super) const MAX_QUERY_TEXT: usize = 256;

impl Gateway {
    pub(super) fn tickets(&self, query: TicketQuery) -> Result<TicketPage> {
        check(
            query
                .text
                .as_ref()
                .is_none_or(|t| t.len() <= MAX_QUERY_TEXT),
            GatewayError::Invalid("text: a ticket search is at most 256 bytes"),
        )?;
        let store = self.lock()?;
        project_exists(&store, query.project)?;
        let closed = query.statuses.iter().any(|s| !s.is_open());
        let text = query.text.as_deref().map(str::to_lowercase);
        let limit = usize::try_from(query.limit.clamp(1, MAX_PAGE)).unwrap_or(1);
        let page = store.ticket_page(query.project, closed, query.before, limit, |t, full| {
            let wanted = if query.statuses.is_empty() {
                t.status.is_open()
            } else {
                query.statuses.contains(&t.status)
            };
            if !wanted
                || query.assignee.as_ref().is_some_and(|a| *a != t.assignee)
                || query.owner.as_ref().is_some_and(|o| *o != t.owner)
                || query.parent.is_some_and(|p| t.parent != Some(p))
            {
                return Ok(false);
            }
            let Some(text) = text.as_deref() else {
                return Ok(true);
            };
            if t.key.to_lowercase().contains(text) || t.title.to_lowercase().contains(text) {
                return Ok(true);
            }
            // Only a text search reads the brief.
            Ok(full()?.brief.to_lowercase().contains(text))
        })?;
        Ok(TicketPage {
            next: page
                .more
                .then(|| page.tickets.last().map(|last| last.number))
                .flatten(),
            tickets: page.tickets,
        })
    }

    pub(super) fn ticket_view(&self, id: Id) -> Result<TicketView> {
        let store = self.lock()?;
        view(&store, stored(&store, id)?.ticket)
    }

    pub(super) fn ticket_history(
        &self,
        id: Id,
        before: Option<u64>,
        limit: u32,
    ) -> Result<TicketHistory> {
        let store = self.lock()?;
        stored(&store, id)?;
        let limit = limit.clamp(1, MAX_PAGE);
        let mut entries = store.ticket_history(id, before, limit + 1)?;
        let next = if entries.len() > limit as usize {
            entries.truncate(limit as usize);
            entries.last().map(|entry| entry.seq)
        } else {
            None
        };
        // Newest first: the page runs from its last entry to its first.
        let posts = match (entries.last(), entries.first()) {
            (Some(oldest), Some(newest)) => store.ticket_posts(id, oldest.seq, newest.seq)?,
            _ => vec![],
        };
        Ok(TicketHistory {
            entries,
            next,
            posts,
        })
    }

    pub(super) fn ticket_trail(&self, id: Id) -> Result<TicketTrail> {
        let store = self.lock()?;
        let ticket = stored(&store, id)?.ticket;
        let history = store.whole_ticket_history(id)?;
        Ok(TicketTrail::from_history(&ticket, &history))
    }

    pub(super) fn agent_queue(&self, agent: String) -> Result<AgentQueue> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let store = self.lock()?;
        let definition = crate::agents::find(&agents, &agent)?.definition;
        let party = Party::Agent(agent.clone());
        let mut queue = AgentQueue {
            agent: agent.clone(),
            max_active: definition.max_active,
            active_count: 0,
            active: vec![],
            ready: vec![],
            waiting: vec![],
            in_review: vec![],
            reviewing: vec![],
            recently_closed: store.closed_tickets_of(&party, RECENTLY_CLOSED)?,
        };
        for t in store.open_tickets_of(&party)? {
            let holds = t.assignee == party;
            let owns = t.owner == party;
            // A disabled or unstaffed agent keeps its tickets, but they wait
            // on it (AGT-007, AGT-033).
            let blocked = if definition.disabled {
                Some(AgentBlock::Disabled)
            } else if !staffed(&store, t.project, &agent) {
                Some(AgentBlock::NotStaffed)
            } else {
                None
            };
            match t.status {
                TicketStatus::Active | TicketStatus::Ready if holds && blocked.is_some() => {
                    queue.waiting.push(WaitingTicket {
                        on: t.waiting.clone(),
                        ticket: t,
                        blocked,
                    })
                }
                TicketStatus::Active if holds => queue.active.push(t),
                TicketStatus::Ready if holds => queue.ready.push(t),
                TicketStatus::Waiting if owns => queue.waiting.push(WaitingTicket {
                    on: t.waiting.clone(),
                    ticket: t,
                    blocked,
                }),
                TicketStatus::Review if owns => queue.in_review.push(t),
                TicketStatus::Review if holds => queue.reviewing.push(t),
                _ => {}
            }
        }
        queue.active_count = u32::try_from(queue.active.len()).unwrap_or(u32::MAX);
        // The order the agent takes them (AGT-040).
        queue.ready.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then(a.status_since.cmp(&b.status_since))
                .then(a.number.cmp(&b.number))
        });
        Ok(queue)
    }

    pub(super) fn open_ticket(&self, draft: TicketDraft) -> Result<TicketView> {
        self.open_ticket_as(&Changer::User, draft, None)
    }

    /// Open a ticket as `by`. An agent opens one only in the project of
    /// the conversation it works in, for an owner its routes allow
    /// (AGT-050), within the open tickets it may have opened and those
    /// its run may open (TKT-061); it is the ticket's requester.
    /// `asking` is the ticket the agent opening it works, told when this
    /// one closes (TKT-054).
    pub(super) fn open_ticket_as(
        &self,
        by: &Changer,
        draft: TicketDraft,
        asking: Option<Id>,
    ) -> Result<TicketView> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        let chain = self.run_chain(&store, by).unwrap_or_default();
        self.open_ticket_locked(&mut store, &agents, by, draft, asking, |_| {
            crate::store::Fired {
                chain,
                ..crate::store::Fired::default()
            }
        })
    }

    /// The firing chain an agent's change carries when a trigger's message
    /// started the run it comes from, in its conversation or one of that
    /// conversation's helpers (TRG-041).
    fn run_chain(&self, store: &Store, by: &Changer) -> Option<Vec<Id>> {
        let Changer::Agent { conversation, .. } = by else {
            return None;
        };
        let chains = self
            .run_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut at = Some(*conversation);
        // Helpers nest a bounded number of levels; the bound only guards
        // against a malformed parent loop.
        for _ in 0..64 {
            let id = at?;
            if let Some(claim) = chains.get(&id) {
                return Some(claim.chain.clone());
            }
            at = store.thread(id).ok().and_then(|thread| thread.parent);
        }
        None
    }

    /// [`Gateway::open_ticket_as`] under the state lock, saving the
    /// trigger changes `with` makes of the new ticket in the same
    /// transaction.
    pub(super) fn open_ticket_locked(
        &self,
        store: &mut Store,
        agents: &std::path::Path,
        by: &Changer,
        draft: TicketDraft,
        asking: Option<Id>,
        with: impl FnOnce(&Ticket) -> crate::store::Fired,
    ) -> Result<TicketView> {
        validate_draft(&draft)?;
        let project = store
            .state
            .projects
            .iter()
            .find(|p| p.id == draft.project)
            .ok_or(GatewayError::NotFound("project: no such project"))?;
        let prefix = key_prefix(&project.name);
        check_party(store, agents, draft.project, &draft.owner)?;
        let (requester, actor, run, handed_out) = match by {
            Changer::User => (Requester::User, Actor::User, None, None),
            Changer::Trigger(trigger) => (Requester::Trigger(*trigger), Actor::Gateway, None, None),
            Changer::Agent {
                agent,
                conversation,
            } => {
                let (project, root) =
                    super::ticket_desk::caller(store, agents, agent, *conversation)?;
                check(
                    draft.project == project,
                    GatewayError::Denied(
                        "an agent opens tickets only in its conversation's project",
                    ),
                )?;
                let requester = Requester::Agent(agent.clone());
                let definition = crate::agents::find(agents, agent)?.definition;
                routed(&definition, agent, &requester, &draft.owner)?;
                check(
                    store.open_tickets_requested_by(agent)? < MAX_OPENED_BY_AGENT,
                    GatewayError::Conflict(
                        "you already have 64 open tickets you opened; wait for some to close, or cancel ones no longer needed, before opening more",
                    ),
                )?;
                let running = self
                    .origins
                    .lock()
                    .map_err(super::poisoned("run"))?
                    .get(&root)
                    .copied();
                let last = self
                    .opened_in_run
                    .lock()
                    .map_err(super::poisoned("run"))?
                    .get(&root)
                    .copied();
                // A helper still at work after its agent's run ended counts
                // against that run; a new run starts its own count.
                let origin = running.or(last.map(|(of, _)| of));
                let opened = last
                    .filter(|(of, _)| Some(*of) == origin)
                    .map_or(0, |(_, n)| n);
                check(
                    opened < MAX_OPENED_PER_RUN,
                    GatewayError::Conflict(
                        "a run opens at most 32 tickets; say what else is needed and stop here",
                    ),
                )?;
                // A manager opening work for another agent while working a
                // ticket follows its status there (AGT-094).
                let handed_out = asking
                    .filter(|_| {
                        definition.function == a206_core::Function::Manage
                            && matches!(&draft.owner, Party::Agent(owner) if owner != agent)
                    })
                    .map(|working| crate::store::HandedOut {
                        agent: agent.clone(),
                        working,
                    });
                (
                    requester,
                    Actor::Agent(agent.clone()),
                    origin.map(|origin| (root, origin, opened)),
                    handed_out,
                )
            }
        };
        check(
            store.open_ticket_count(draft.project)? < MAX_OPEN_PER_PROJECT,
            GatewayError::Conflict("the project already has 4,096 open tickets"),
        )?;
        let tickets = project_map(store, draft.project)?;
        let id = Id::new_v4();
        check_relations(&tickets, id, draft.parent, &draft.depends_on)?;
        let number = store.next_ticket_number(draft.project)?;
        let at = now();
        let open_deps = open_among(&tickets, &draft.depends_on);
        let (status, waiting) = if draft.backlog {
            (TicketStatus::Backlog, None)
        } else if open_deps.is_empty() {
            (TicketStatus::Ready, None)
        } else {
            (TicketStatus::Waiting, Some(WaitingOn::Tickets(open_deps)))
        };
        let acceptance: Vec<Criterion> = draft
            .acceptance
            .into_iter()
            .zip(1..)
            .map(|(text, id)| Criterion {
                id,
                text: text.trim().to_owned(),
                check: None,
            })
            .collect();
        let ticket = Ticket {
            id,
            key: format!("{prefix}-{number}"),
            project: draft.project,
            kind: draft.kind,
            title: draft.title.trim().to_owned(),
            brief: draft.brief,
            next_criterion: u32::try_from(acceptance.len()).unwrap_or(0) + 1,
            acceptance,
            status,
            waiting: waiting.clone(),
            priority: draft.priority,
            owner: draft.owner.clone(),
            assignee: draft.owner.clone(),
            requester,
            parent: draft.parent,
            depends_on: draft.depends_on,
            links: draft.links,
            conversations: BTreeMap::new(),
            last_held: Some(LastHeld {
                from: None,
                to: draft.owner.clone(),
                how: Arrival::Opened,
                at,
            }),
            opened_at: at,
            status_since: at,
            revision: 1,
        };
        let mut events = vec![
            TicketEvent::Opened,
            TicketEvent::Held {
                to: draft.owner,
                how: Arrival::Opened,
                note: None,
            },
        ];
        if status != TicketStatus::Ready {
            events.push(TicketEvent::Status {
                from: TicketStatus::Ready,
                to: status,
                waiting,
                reason: None,
            });
        }
        let write = TicketWrite {
            entries: entries(1, at, &actor, events),
            ticket,
            number,
            new: true,
            closure: None,
            asked_from: asking,
            handed_out,
            failure: false,
        };
        let fired = with(&write.ticket);
        store.persist_triggers(&fired, &[], std::slice::from_ref(&write), &[])?;
        // Counted under the state lock it was checked under.
        if let Some((root, origin, opened)) = run {
            self.opened_in_run
                .lock()
                .map_err(super::poisoned("run"))?
                .insert(root, (origin, opened + 1));
        }
        view(store, write.ticket)
    }

    /// Change a ticket as the user. When the change closes it, the leases
    /// lent for it end (AUTH-085).
    pub(super) async fn change_ticket(
        &self,
        id: Id,
        expected_revision: Option<u64>,
        change: TicketChange,
    ) -> Result<TicketView> {
        self.change_ticket_as(&Changer::User, id, expected_revision, vec![change], None)
            .await
    }

    /// Make `changes` to a ticket as `by`, in order, as one change: all of
    /// them are written, under one revision, or none. An agent's changes
    /// are each checked against what it may do to the ticket as it stands
    /// when they are written (TKT-060). `note` goes with the handoff to the
    /// user that a change to Waiting on the user makes.
    pub(super) async fn change_ticket_as(
        &self,
        by: &Changer,
        id: Id,
        expected_revision: Option<u64>,
        changes: Vec<TicketChange>,
        note: Option<String>,
    ) -> Result<TicketView> {
        let reopening = changes
            .iter()
            .any(|change| matches!(change, TicketChange::Status(StatusChange::Reopen)));
        // Held until the reopen is written: no lend, close cleanup or other
        // reopen runs for the ticket meanwhile.
        let _reopen = if reopening {
            let (guard, lends) = self.begin_reopen(id)?;
            let (closed, unconfirmed) = {
                let store = self.lock()?;
                let closed = !stored(&store, id)?.ticket.status.is_open();
                (closed, closed && !store.ticket_closure_confirmed(id)?)
            };
            // Only a closed ticket reopens; an open one keeps its leases
            // and is refused when the change is written.
            if unconfirmed || (closed && lends.uncertain) {
                // Ending them when it closed failed, or a lend the gateway
                // never heard back from is not yet withdrawn: a lease lent
                // before it closed must not come back with it, so they end
                // first, and the ticket stays closed if they cannot. The
                // guard goes with the broker call, so a dropped request
                // keeps the ticket counted until the broker answered.
                let this = self.clone();
                let (guard, ended) = tokio::spawn(async move {
                    let ended = this.try_end_ticket_leases(id).await;
                    (guard, ended)
                })
                .await?;
                ended?;
                Some(guard)
            } else {
                Some(guard)
            }
        } else {
            None
        };
        let (view, closed) = self.write_ticket_change(by, id, expected_revision, changes, note)?;
        // The change is saved: tickets it freed start, and news it queued
        // is delivered, now rather than at the supervisor's next look, and
        // before any cleanup that a dropped request would cut short.
        self.tickets_changed();
        if let Some((closure, cleaning)) = closed {
            // The cleanup runs in its own task holding the count, so a
            // dropped request leaves the ticket counted as cleaning until
            // the broker answered; awaited here, detached only when this
            // future is dropped.
            let this = self.clone();
            tokio::spawn(async move {
                let _cleaning = cleaning;
                // A lend in flight when it closed may make its lease after
                // the broker ends the ticket's leases, so that closure is
                // left unconfirmed: a reopen ends the leases again first.
                // Lends starting after the write see the ticket closed; one
                // that failed unanswered is withdrawn with the leases.
                // The change is saved, so a failure is logged rather than
                // returned: the gateway never names a closed ticket on a
                // credential use, so its leases cannot be spent; they end
                // at their own time limit, or before the ticket reopens. A
                // closure left unconfirmed has its leases ended again
                // before a reopen.
                let ended = async {
                    let lending = this.lending_for(id)?.running;
                    this.try_end_ticket_leases(id).await?;
                    if !lending {
                        this.lock()?.confirm_ticket_closure(id, closure)?;
                    }
                    Ok::<_, GatewayError>(())
                };
                if let Err(error) = ended.await {
                    crate::error::handle("end_ticket_leases", &error);
                }
            })
            .await?;
        }
        Ok(view)
    }

    /// Ask the broker to end the leases lent for a ticket, and to withdraw
    /// every lend for it the gateway never heard back from, when there is a
    /// vault.
    async fn try_end_ticket_leases(&self, ticket: Id) -> Result<()> {
        let root = self.lock()?.root.clone();
        let unanswered = self.uncertain_lends(ticket)?;
        if a206_broker::vault_path(&root).exists() {
            let pairing = self.pairing()?;
            crate::provider::end_ticket_leases(&root, pairing.as_ref(), ticket).await?;
            for &lease in &unanswered {
                crate::provider::withdraw_lease(&root, pairing.as_ref(), lease).await?;
            }
        }
        // Without a vault no lease can be made.
        self.lends_withdrawn(ticket, &unanswered)
    }

    /// Write a change; when it closed the ticket, the closure it began.
    fn write_ticket_change(
        &self,
        changer: &Changer,
        id: Id,
        expected_revision: Option<u64>,
        changes: Vec<TicketChange>,
        note: Option<String>,
    ) -> Result<(TicketView, Option<(Id, super::lending::CleanupGuard)>)> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        let StoredTicket { ticket, number } = stored(&store, id)?;
        check(
            !changes.is_empty(),
            GatewayError::Invalid("a change names something to change"),
        )?;
        let (by, agent) = match changer {
            Changer::User => (Actor::User, None),
            Changer::Trigger(_) => (Actor::Gateway, None),
            Changer::Agent {
                agent,
                conversation,
            } => {
                let project =
                    super::ticket_desk::caller_project(&store, &agents, agent, *conversation)?;
                check(
                    ticket.project == project,
                    GatewayError::NotFound("ticket: no such ticket in this project"),
                )?;
                (Actor::Agent(agent.clone()), Some(agent.as_str()))
            }
        };
        let comments = changes
            .iter()
            .all(|change| matches!(change, TicketChange::Comment(_)));
        match expected_revision {
            None if comments => {}
            Some(expected) => check(
                expected == ticket.revision,
                GatewayError::Conflict("the ticket changed since it was read"),
            )?,
            None => {
                return Err(GatewayError::Invalid(
                    "expected_revision: changes other than comments name the revision they read",
                ));
            }
        }
        // Refused before the project's tickets are read: no change an
        // agent makes gives it a place on the ticket it lacked, so each is
        // checked here against the ticket as stored, and again below
        // against the ticket as the changes before it left it.
        // Whom an agent may hand work to, and whose work a manager may
        // move, is read under the state lock, as agent saves write it.
        let definition = match agent {
            Some(agent)
                if changes
                    .iter()
                    .any(|c| matches!(c, TicketChange::HandOff { .. })) =>
            {
                Some(crate::agents::find(&agents, agent)?.definition)
            }
            _ => None,
        };
        let team = super::ticket_desk::team(definition.as_ref());
        // A manager handing work out while working a ticket follows its
        // status there (AGT-094).
        let handed_out = match (changer, &definition) {
            (
                Changer::Agent {
                    agent,
                    conversation,
                },
                Some(definition),
            ) if definition.function == a206_core::Function::Manage => {
                let (_, holder) =
                    super::ticket_desk::caller(&store, &agents, agent, *conversation)?;
                store
                    .open_ticket_worked_in(agent, holder)?
                    .filter(|working| *working != id)
                    .map(|working| crate::store::HandedOut {
                        agent: agent.clone(),
                        working,
                    })
            }
            _ => None,
        };
        if let Some(agent) = agent {
            for change in &changes {
                super::ticket_desk::agent_may(&ticket, agent, change, team)?;
            }
        }
        let at = now();
        let tickets = project_map(&store, ticket.project)?;
        let mut next = ticket.clone();
        let mut events = vec![];
        for change in changes {
            // An agent's change is checked against the ticket as the changes
            // before it left it.
            if let Some(agent) = agent {
                super::ticket_desk::agent_may(&next, agent, &change, team)?;
            }
            match change {
                TicketChange::Edit(edit) => {
                    edit_ticket(&tickets, &mut next, edit, at, &mut events)?
                }
                TicketChange::Assign { to } => {
                    open(&next)?;
                    check(
                        next.status != TicketStatus::Active,
                        GatewayError::Conflict(
                            "a ticket cannot be reassigned while a run works it; move it to Waiting first",
                        ),
                    )?;
                    check_party(&store, &agents, next.project, &to)?;
                    check(
                        next.owner != to || next.assignee != to,
                        GatewayError::Conflict("the ticket is already assigned there"),
                    )?;
                    if next.owner != to {
                        events.push(TicketEvent::Owner {
                            from: next.owner.clone(),
                            to: to.clone(),
                        });
                        next.owner = to.clone();
                    }
                    hold(&mut next, to, Arrival::Assigned, None, at, &mut events);
                    // The user answered by reassigning: it no longer waits on
                    // them. A ticket in review goes back to work for its new
                    // owner, its review set aside.
                    if next.waiting == Some(WaitingOn::User) || next.status == TicketStatus::Review
                    {
                        ready(&tickets, &mut next, at, &mut events);
                    }
                }
                TicketChange::Status(status) => {
                    if agent.is_some()
                        && status == StatusChange::Done
                        && next.kind == TicketKind::Task
                    {
                        // Work its owner's definition sends for review is
                        // not closed by an agent's own say-so (TKT-051),
                        // whether or not a listed reviewer can take it now:
                        // submitted, it goes to the requester or the user.
                        check(
                            !lists_reviewers(&agents, &next.owner)?,
                            GatewayError::Denied(
                                "the ticket's owner has reviewers: send it for review with ticket_submit",
                            ),
                        )?;
                    }
                    move_status(&tickets, &mut next, status, at, &mut events)?
                }
                TicketChange::HandOff { to, note } => {
                    open(&next)?;
                    validate_text("note", &note, MAX_REASON, true)?;
                    check(
                        matches!(to, Party::Agent(_)),
                        GatewayError::Invalid(
                            "to: a ticket is handed off to an agent; to ask the user, wait on them",
                        ),
                    )?;
                    check(
                        matches!(next.status, TicketStatus::Ready | TicketStatus::Active),
                        GatewayError::Conflict("only a Ready or Active ticket is handed off"),
                    )?;
                    check(
                        next.owner != to,
                        GatewayError::Conflict("the ticket is already that agent's"),
                    )?;
                    if let (Some(agent), Some(definition)) = (agent, &definition) {
                        // A manager moving its team's work keeps it within
                        // the team: its routes only, not its reviewers or
                        // the ticket's requester (AGT-092).
                        if next.owner != Party::Agent(agent.to_owned())
                            && let Party::Agent(target) = &to
                            && !team.contains(target)
                        {
                            return Err(GatewayError::NotRouted {
                                agent: agent.to_owned(),
                                to: target.clone(),
                                routes: team.to_vec(),
                                reviewers: vec![],
                            });
                        }
                        routed(definition, agent, &next.requester, &to)?;
                    }
                    check_party(&store, &agents, next.project, &to)?;
                    let earlier = recent_handoffs(&store, id, &by, &events)?;
                    if earlier.len() >= MAX_HANDOFFS {
                        // Passed on too often without the user: it is theirs
                        // to decide where it goes (TKT-053).
                        let note = loop_note(&next.owner, &to, &earlier);
                        set_status(
                            &mut next,
                            TicketStatus::Waiting,
                            Some(WaitingOn::User),
                            None,
                            at,
                            &mut events,
                        );
                        hold(
                            &mut next,
                            Party::User,
                            Arrival::AskedUser,
                            Some(note),
                            at,
                            &mut events,
                        );
                    } else {
                        events.push(TicketEvent::Owner {
                            from: next.owner.clone(),
                            to: to.clone(),
                        });
                        next.owner = to.clone();
                        hold(
                            &mut next,
                            to,
                            Arrival::HandedOff,
                            Some(note),
                            at,
                            &mut events,
                        );
                        // The new owner starts it in its own conversation,
                        // from Ready (TKT-050).
                        if next.status == TicketStatus::Active {
                            ready(&tickets, &mut next, at, &mut events);
                        }
                    }
                }
                TicketChange::Submit => {
                    open(&next)?;
                    check(
                        matches!(next.status, TicketStatus::Ready | TicketStatus::Active)
                            && next.assignee == next.owner,
                        GatewayError::Conflict(
                            "only a Ready or Active ticket its owner holds is sent for review",
                        ),
                    )?;
                    let reviewer = reviewer_for(&store, &agents, &next)?;
                    set_status(&mut next, TicketStatus::Review, None, None, at, &mut events);
                    hold(
                        &mut next,
                        reviewer,
                        Arrival::SentForReview,
                        None,
                        at,
                        &mut events,
                    );
                }
                TicketChange::Review(verdict) => {
                    check(
                        next.status == TicketStatus::Review,
                        GatewayError::Conflict("only a ticket in review is reviewed"),
                    )?;
                    match verdict {
                        Verdict::Approve => {
                            move_status(&tickets, &mut next, StatusChange::Done, at, &mut events)?
                        }
                        Verdict::RequestChanges(comment) => {
                            validate_text("comment", &comment, MAX_COMMENT, true)?;
                            events.push(TicketEvent::Comment(comment));
                            let earlier = recent_handoffs(&store, id, &by, &events)?;
                            if earlier.len() >= MAX_HANDOFFS {
                                let owner = next.owner.clone();
                                let note = loop_note(&next.assignee, &owner, &earlier);
                                set_status(
                                    &mut next,
                                    TicketStatus::Waiting,
                                    Some(WaitingOn::User),
                                    None,
                                    at,
                                    &mut events,
                                );
                                hold(
                                    &mut next,
                                    Party::User,
                                    Arrival::AskedUser,
                                    Some(note),
                                    at,
                                    &mut events,
                                );
                            } else {
                                // Back to its owner, who works it again
                                // from Ready in its own conversation.
                                let owner = next.owner.clone();
                                hold(&mut next, owner, Arrival::Returned, None, at, &mut events);
                                ready(&tickets, &mut next, at, &mut events);
                            }
                        }
                    }
                }
                TicketChange::Comment(text) => {
                    validate_text("comment", &text, MAX_COMMENT, true)?;
                    events.push(TicketEvent::Comment(text));
                }
                TicketChange::AddCriterion(text) => {
                    open(&next)?;
                    validate_text("acceptance", &text, MAX_CRITERION, true)?;
                    check(
                        next.acceptance.len() < MAX_CRITERIA,
                        GatewayError::Invalid("acceptance: a ticket has at most 64 criteria"),
                    )?;
                    let id = next.next_criterion;
                    next.next_criterion = id.checked_add(1).ok_or(GatewayError::Conflict(
                        "the ticket's criterion ids are exhausted",
                    ))?;
                    let text = text.trim().to_owned();
                    next.acceptance.push(Criterion {
                        id,
                        text: text.clone(),
                        check: None,
                    });
                    events.push(TicketEvent::CriterionAdded { id, text });
                }
                TicketChange::RemoveCriterion(id) => {
                    open(&next)?;
                    let at = next
                        .acceptance
                        .iter()
                        .position(|c| c.id == id)
                        .ok_or(GatewayError::NotFound("acceptance: no such criterion"))?;
                    let removed = next.acceptance.remove(at);
                    events.push(TicketEvent::CriterionRemoved {
                        id,
                        text: removed.text,
                    });
                }
                TicketChange::Check {
                    criterion,
                    evidence,
                } => {
                    open(&next)?;
                    validate_text("evidence", &evidence, MAX_EVIDENCE, true)?;
                    let c = next
                        .acceptance
                        .iter_mut()
                        .find(|c| c.id == criterion)
                        .ok_or(GatewayError::NotFound("acceptance: no such criterion"))?;
                    check(
                        c.check.is_none(),
                        GatewayError::Conflict("the criterion is already checked"),
                    )?;
                    c.check = Some(CriterionCheck {
                        evidence: evidence.clone(),
                        by: by.clone(),
                        at,
                    });
                    events.push(TicketEvent::Checked {
                        id: criterion,
                        evidence,
                    });
                }
            }
        }
        if let Some(note) = note {
            validate_text("reason", &note, MAX_REASON, true)?;
            let mut noted = false;
            for event in &mut events {
                if let TicketEvent::Held {
                    how: Arrival::AskedUser,
                    note: held,
                    ..
                } = event
                {
                    *held = Some(note.clone());
                    noted = true;
                }
            }
            check(
                noted,
                GatewayError::Invalid("note: a note goes only with a handoff to the user"),
            )?;
        }
        next.revision = next
            .revision
            .checked_add(1)
            .ok_or(GatewayError::Conflict("the ticket's revision is exhausted"))?;
        let first = store.last_ticket_entry(id)? + 1;
        // Each closure is told apart, so a late confirmation from an
        // earlier one cannot vouch for this one.
        let closure = (ticket.status.is_open() && !next.status.is_open()).then(Id::new_v4);
        let mut writes = vec![TicketWrite {
            entries: entries(first, at, &by, events),
            ticket: next.clone(),
            number,
            new: false,
            closure,
            asked_from: None,
            handed_out,
            failure: false,
        }];
        // What waits on this ticket follows it: tickets waiting for it return
        // to Ready when it closes, and Ready tickets that depend on it wait
        // again when it reopens.
        let mut after = tickets;
        after.insert(next.id, TicketSummary::of(&next, number));
        if ticket.status.is_open() != next.status.is_open() {
            writes.extend(dependents(&store, &after, &next, at)?);
        }
        // The agent working this ticket hears of the change, and when it
        // closed, so do the agents working tickets that depend on it or
        // its parent (AGT-042).
        let mut wakes: Vec<_> =
            super::ticket_work::wake_for(&next, &by, &writes[0].entries, &|id| {
                after
                    .get(&id)
                    .map_or_else(|| id.to_string(), |t| format!("{} {}", t.key, t.title))
            })
            .into_iter()
            .collect();
        if ticket.status.is_open() && !next.status.is_open() {
            let how = writes[0]
                .entries
                .iter()
                .find_map(|e| match &e.event {
                    TicketEvent::Status { reason, .. } => Some(reason.clone()),
                    _ => None,
                })
                .flatten()
                .map_or_else(String::new, |reason| format!(" ({reason})"));
            let closed = format!("\"{}\" closed as {}{how}", next.title, next.status.label());
            for t in after.values() {
                let line = if t.depends_on.contains(&next.id) {
                    format!(
                        "ticket {}, which this ticket depends on, {closed}",
                        next.key
                    )
                } else if next.parent == Some(t.id) {
                    format!("child ticket {} {closed}", next.key)
                } else {
                    continue;
                };
                if t.id == next.id || t.status != TicketStatus::Active {
                    continue;
                }
                let held = stored(&store, t.id)?.ticket;
                wakes.extend(super::ticket_work::wake_with(&held, &by, vec![line]));
            }
            // The agent that asked for it is told on the ticket it asked
            // from, unless it already heard as its parent or dependent
            // (TKT-054).
            if let Requester::Agent(requester) = &next.requester
                && let Some(asking) = store.ticket_asking(next.id)?
                && asking.assignee == Party::Agent(requester.clone())
                && next.parent != Some(asking.id)
                && !asking.depends_on.contains(&next.id)
            {
                let line = format!("ticket {}, which you asked for, {closed}", next.key);
                wakes.extend(super::ticket_work::wake_with(&asking, &by, vec![line]));
            }
        }
        let chain = self.run_chain(&store, changer);
        store.persist_tickets_chained(&writes, &wakes, chain)?;
        // A run works a ticket only while it is Active: moved elsewhere by
        // the user, or from any other conversation, the agent's run in its
        // conversation stops, under the same lock, so its outcome is never
        // recorded against the move. A call from that run itself, or from
        // a helper under it, is not stopped: the run ends when it returns.
        // A run that moved its own ticket and is still under way stops at
        // the next move made from elsewhere.
        let moved = ticket.status != next.status || ticket.assignee != next.assignee;
        let working = if ticket.status == TicketStatus::Active
            && let Party::Agent(agent) = &ticket.assignee
        {
            ticket.conversations.get(agent).copied()
        } else {
            // Moved by its own run, which went on, to whoever then holds it.
            self.ticket_run_running(id)?
        };
        if next.status != TicketStatus::Active
            && moved
            && let Some(conversation) = working
        {
            if matches!(changer, Changer::Agent { conversation: from, .. }
                if super::ticket_desk::within(&store, *from, conversation))
            {
                // Whether the gateway started it or the user did, the run
                // that moved it goes on until a move from elsewhere.
                self.ticket_moved_by_run(id, conversation)?;
            } else {
                match super::delegation::cancel_locked(self, &mut store, conversation) {
                    Ok(_) | Err(GatewayError::NotFound(_)) => {}
                    // The change is saved; the run ends on its own.
                    Err(error) => {
                        crate::error::handle("ticket_run_cancel", &error);
                    }
                }
            }
        }
        // Counted before the state lock is released, so a reopen or lend
        // after this write waits for the cleanup that follows it.
        let closure = closure
            .map(|closure| Ok::<_, GatewayError>((closure, self.begin_close_cleanup(id)?)))
            .transpose()?;
        Ok((view(&store, next)?, closure))
    }
}

pub(super) fn stored(store: &Store, id: Id) -> Result<StoredTicket> {
    store
        .ticket(id)?
        .ok_or(GatewayError::NotFound("ticket: no such ticket"))
}

fn project_exists(store: &Store, project: Id) -> Result<()> {
    check(
        store.state.projects.iter().any(|p| p.id == project),
        GatewayError::NotFound("project: no such project"),
    )
}

/// Every ticket of a project by id, open and closed, as summaries.
pub(super) fn project_map(store: &Store, project: Id) -> Result<Map> {
    Ok(store
        .project_summaries(project)?
        .into_iter()
        .map(|t| (t.id, t))
        .collect())
}

pub(super) fn view(store: &Store, ticket: Ticket) -> Result<TicketView> {
    let mut children = BTreeMap::new();
    for child in store.ticket_children(ticket.id)? {
        *children.entry(child.status).or_insert(0) += 1;
    }
    Ok(TicketView {
        recent: store.ticket_history(ticket.id, None, RECENT)?,
        ticket,
        children,
    })
}

pub(super) fn staffed(store: &Store, project: Id, agent: &str) -> bool {
    store
        .state
        .staffing
        .iter()
        .any(|s| s.project == project && s.agent == agent)
}

pub(super) fn entries(
    first: u64,
    at: u64,
    by: &Actor,
    events: Vec<TicketEvent>,
) -> Vec<TicketEntry> {
    events
        .into_iter()
        .zip(first..)
        .map(|(event, seq)| TicketEntry {
            seq,
            at,
            by: by.clone(),
            event,
        })
        .collect()
}

/// Check a new ticket's text and links against their bounds.
pub(super) fn validate_draft(draft: &TicketDraft) -> Result<()> {
    validate_text("title", &draft.title, MAX_TITLE, true)?;
    validate_text("brief", &draft.brief, MAX_BRIEF, false)?;
    validate_links(&draft.links)?;
    check(
        draft.acceptance.len() <= MAX_CRITERIA,
        GatewayError::Invalid("acceptance: a ticket has at most 64 criteria"),
    )?;
    for criterion in &draft.acceptance {
        validate_text("acceptance", criterion, MAX_CRITERION, true)?;
    }
    Ok(())
}

fn validate_text(field: &'static str, text: &str, max: usize, required: bool) -> Result<()> {
    let message = match field {
        "title" => "title: a ticket title is 1–160 bytes",
        "brief" => "brief: a ticket brief is at most 16 KiB",
        "acceptance" => "acceptance: a criterion is 1–1,024 bytes",
        "comment" => "comment: a comment is 1–8 KiB",
        "evidence" => "evidence: evidence is 1–4 KiB",
        "reason" => "reason: a reason is 1–2 KiB",
        "note" => "note: a handoff note is 1–2 KiB",
        _ => "a ticket field is out of bounds",
    };
    check(
        text.len() <= max && (!required || !text.trim().is_empty()),
        GatewayError::Invalid(message),
    )
}

fn validate_links(links: &[Link]) -> Result<()> {
    check(
        links.len() <= MAX_LINKS
            && links.iter().all(|link| {
                let target = link.target();
                !target.trim().is_empty()
                    && target.len() <= MAX_LINK
                    && !target.chars().any(char::is_control)
            }),
        GatewayError::Invalid("links: a ticket has at most 32 links of 1–2,048 bytes each"),
    )
}

/// A new owner or assignee that is an agent must be enabled and staffed on
/// the ticket's project: a ticket carries no authority, so whoever works it
/// does so under their own staffing (TKT-003, AGT-007).
pub(super) fn check_party(
    store: &Store,
    agents: &std::path::Path,
    project: Id,
    party: &Party,
) -> Result<()> {
    if let Party::Agent(agent) = party {
        check(
            !agent.is_empty() && agent.len() <= MAX_AGENT_ID,
            GatewayError::Invalid("owner: an agent id is 1–64 bytes"),
        )?;
        check(
            staffed(store, project, agent),
            GatewayError::Conflict("the agent is not staffed on the ticket's project"),
        )?;
        // Read under the state lock, as staffing reads it.
        check(
            !crate::agents::find(agents, agent)?.definition.disabled,
            GatewayError::Conflict("the agent is disabled and takes no new tickets"),
        )?;
    }
    Ok(())
}

/// Who reviews `ticket` (TKT-051): the first of its owner's reviewers who
/// is staffed on the project and enabled, else its requester if that is
/// another such agent, else the user.
fn reviewer_for(store: &Store, agents: &std::path::Path, ticket: &Ticket) -> Result<Party> {
    if let Some(reviewer) = owner_reviewer(store, agents, ticket)? {
        return Ok(Party::Agent(reviewer));
    }
    match &ticket.requester {
        Requester::Agent(requester) if reviews(store, agents, ticket, requester)? => {
            Ok(Party::Agent(requester.clone()))
        }
        _ => Ok(Party::User),
    }
}

/// Whether `owner`'s definition lists any reviewer. One deleted since
/// lists none.
fn lists_reviewers(agents: &std::path::Path, owner: &Party) -> Result<bool> {
    let Party::Agent(owner) = owner else {
        return Ok(false);
    };
    match crate::agents::find(agents, owner) {
        Ok(found) => Ok(!found.definition.reviewers.is_empty()),
        Err(crate::agents::AgentError::Unknown(_)) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The first reviewer listed by the owner's definition that can review
/// the ticket now, if any.
fn owner_reviewer(
    store: &Store,
    agents: &std::path::Path,
    ticket: &Ticket,
) -> Result<Option<String>> {
    let Party::Agent(owner) = &ticket.owner else {
        return Ok(None);
    };
    for reviewer in &crate::agents::find(agents, owner)?.definition.reviewers {
        if reviews(store, agents, ticket, reviewer)? {
            return Ok(Some(reviewer.clone()));
        }
    }
    Ok(None)
}

/// Whether `agent` can review the ticket: not its owner, staffed on its
/// project and enabled.
fn reviews(store: &Store, agents: &std::path::Path, ticket: &Ticket, agent: &str) -> Result<bool> {
    if Party::Agent(agent.to_owned()) == ticket.owner || !staffed(store, ticket.project, agent) {
        return Ok(false);
    }
    match crate::agents::find(agents, agent) {
        Ok(found) => Ok(!found.definition.disabled),
        // Listed but deleted since: it reviews nothing.
        Err(crate::agents::AgentError::Unknown(_)) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Whether `agent` may make `to` a ticket's owner: an agent in its
/// routes or reviewers, the ticket's requester, or the user (AGT-050).
/// Refused naming what would allow it (AGT-052).
pub(super) fn routed(
    definition: &a206_core::AgentDraft,
    agent: &str,
    requester: &Requester,
    to: &Party,
) -> Result<()> {
    let Party::Agent(to) = to else {
        return Ok(());
    };
    if definition.routes.contains(to)
        || definition.reviewers.contains(to)
        || *requester == Requester::Agent(to.clone())
    {
        return Ok(());
    }
    Err(GatewayError::NotRouted {
        agent: agent.to_owned(),
        to: to.clone(),
        routes: definition.routes.clone(),
        reviewers: definition.reviewers.clone(),
    })
}

/// The ticket's handoffs and returns since the user was last involved in
/// it, newest first, at most [`MAX_HANDOFFS`]: those in `pending`, about
/// to be written by `by`, then the saved ones, read in pages back to the
/// user's latest entry.
fn recent_handoffs(
    store: &Store,
    ticket: Id,
    by: &Actor,
    pending: &[TicketEvent],
) -> Result<Vec<String>> {
    const PAGE: u32 = 64;
    if *by == Actor::User {
        return Ok(vec![]);
    }
    let passed = |event: &TicketEvent| {
        matches!(
            event,
            TicketEvent::Held {
                how: Arrival::HandedOff | Arrival::Returned,
                ..
            }
        )
    };
    let mut found: Vec<String> = pending
        .iter()
        .rev()
        .filter(|event| passed(event))
        .map(|event| {
            super::ticket_work::describe(&TicketEntry {
                seq: 0,
                at: 0,
                by: by.clone(),
                event: event.clone(),
            })
        })
        .collect();
    let mut before = None;
    while found.len() < MAX_HANDOFFS {
        let page = store.ticket_history(ticket, before, PAGE)?;
        for entry in &page {
            if entry.by == Actor::User {
                return Ok(found);
            }
            if passed(&entry.event) {
                found.push(super::ticket_work::describe(entry));
                if found.len() == MAX_HANDOFFS {
                    return Ok(found);
                }
            }
        }
        match page.last() {
            Some(oldest) if page.len() == PAGE as usize => before = Some(oldest.seq),
            _ => break,
        }
    }
    found.truncate(MAX_HANDOFFS);
    Ok(found)
}

/// What the user is told when a handoff from `from` to `to` was stopped
/// for the loop limit, with the handoffs before it, within a reason's
/// bound.
fn loop_note(from: &Party, to: &Party, earlier: &[String]) -> String {
    let mut note = format!(
        "This ticket was handed off or returned {MAX_HANDOFFS} times without you, so the next handoff, from {from} to {to}, comes to you instead: say who should take it. The latest handoffs, newest first:"
    );
    // Every handoff is listed, each cut to an equal share of the room
    // left, so one long note never hides the others.
    let each = MAX_REASON.saturating_sub(note.len()) / earlier.len().max(1);
    for line in earlier {
        let line = format!("\n- {line}");
        let mut end = line.len().min(each);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        note.push_str(&line[..end]);
    }
    note
}

fn open(ticket: &Ticket) -> Result<()> {
    check(
        ticket.status.is_open(),
        GatewayError::Conflict("the ticket is closed; reopen it first"),
    )
}

/// TKT-004: the parent is another ticket of the project, the chain through
/// it is at most [`MAX_DEPTH`] deep counting the ticket's own descendants,
/// and neither the parents nor the dependencies form a cycle.
fn check_relations(
    tickets: &Map,
    id: Id,
    parent: Option<Id>,
    depends_on: &BTreeSet<Id>,
) -> Result<()> {
    if let Some(parent) = parent {
        check(
            parent != id && tickets.contains_key(&parent),
            GatewayError::Invalid("parent: the parent must be another ticket of the project"),
        )?;
        // The ticket's own level plus its ancestors.
        let mut above = 1;
        let mut current = Some(parent);
        while let Some(at) = current {
            check(
                at != id,
                GatewayError::Invalid("parent: tickets cannot be their own ancestors"),
            )?;
            above += 1;
            check(
                above <= MAX_DEPTH,
                GatewayError::Invalid("parent: tickets nest at most 8 deep"),
            )?;
            current = tickets.get(&at).and_then(|t| t.parent);
        }
        check(
            above + below(tickets, id, 0) <= MAX_DEPTH,
            GatewayError::Invalid("parent: tickets nest at most 8 deep"),
        )?;
    }
    check(
        depends_on.len() <= MAX_DEPENDS_ON,
        GatewayError::Invalid("depends_on: a ticket depends on at most 32 tickets"),
    )?;
    check(
        depends_on
            .iter()
            .all(|dep| *dep != id && tickets.contains_key(dep)),
        GatewayError::Invalid("depends_on: dependencies must be other tickets of the project"),
    )?;
    // Does anything the ticket would depend on depend on it?
    let mut seen = BTreeSet::new();
    let mut stack: Vec<Id> = depends_on.iter().copied().collect();
    while let Some(at) = stack.pop() {
        check(
            at != id,
            GatewayError::Invalid("depends_on: dependencies cannot form a cycle"),
        )?;
        if seen.insert(at)
            && let Some(t) = tickets.get(&at)
        {
            stack.extend(t.depends_on.iter().copied());
        }
    }
    Ok(())
}

/// Levels of descendants below `id`.
fn below(tickets: &Map, id: Id, depth: usize) -> usize {
    if depth > MAX_DEPTH {
        return depth;
    }
    tickets
        .values()
        .filter(|t| t.parent == Some(id))
        .map(|child| 1 + below(tickets, child.id, depth + 1))
        .max()
        .unwrap_or(0)
}

pub(super) fn open_among(tickets: &Map, ids: &BTreeSet<Id>) -> BTreeSet<Id> {
    ids.iter()
        .copied()
        .filter(|id| tickets.get(id).is_some_and(|t| t.status.is_open()))
        .collect()
}

/// An edit's own fields as the writer checks them, before what it changes.
pub(super) fn validate_edit(edit: &TicketEdit) -> Result<()> {
    validate_text("title", &edit.title, MAX_TITLE, true)?;
    validate_text("brief", &edit.brief, MAX_BRIEF, false)?;
    validate_links(&edit.links)
}

/// The fields `edit` changes on `ticket`, as the writer reads them (a
/// title is trimmed).
pub(super) fn edited_fields(ticket: &Ticket, edit: &TicketEdit) -> Vec<TicketField> {
    let mut fields = vec![];
    if edit.title.trim() != ticket.title {
        fields.push(TicketField::Title);
    }
    if edit.brief != ticket.brief {
        fields.push(TicketField::Brief);
    }
    if edit.priority != ticket.priority {
        fields.push(TicketField::Priority);
    }
    if edit.parent != ticket.parent {
        fields.push(TicketField::Parent);
    }
    if edit.depends_on != ticket.depends_on {
        fields.push(TicketField::DependsOn);
    }
    if edit.links != ticket.links {
        fields.push(TicketField::Links);
    }
    fields
}

fn edit_ticket(
    tickets: &Map,
    next: &mut Ticket,
    edit: TicketEdit,
    at: u64,
    events: &mut Vec<TicketEvent>,
) -> Result<()> {
    open(next)?;
    validate_edit(&edit)?;
    check_relations(tickets, next.id, edit.parent, &edit.depends_on)?;
    let fields = edited_fields(next, &edit);
    check(
        !fields.is_empty(),
        GatewayError::Conflict("the edit changes nothing"),
    )?;
    next.title = edit.title.trim().to_owned();
    next.brief = edit.brief;
    next.priority = edit.priority;
    next.parent = edit.parent;
    next.depends_on = edit.depends_on;
    next.links = edit.links;
    events.push(TicketEvent::Edited { fields });
    // A ready ticket that now depends on open tickets waits for them.
    if next.status == TicketStatus::Ready {
        let open_deps = open_among(tickets, &next.depends_on);
        if !open_deps.is_empty() {
            set_status(
                next,
                TicketStatus::Waiting,
                Some(WaitingOn::Tickets(open_deps)),
                None,
                at,
                events,
            );
        }
    }
    Ok(())
}

fn move_status(
    tickets: &Map,
    next: &mut Ticket,
    change: StatusChange,
    at: u64,
    events: &mut Vec<TicketEvent>,
) -> Result<()> {
    use TicketStatus::*;
    let from = next.status;
    match change {
        StatusChange::Backlog => {
            check(
                matches!(from, Ready | Waiting | Review),
                GatewayError::Conflict(
                    "only a Ready, Waiting or Review ticket moves to the Backlog",
                ),
            )?;
            resume_owner(next, at, events);
            set_status(next, Backlog, None, None, at, events);
        }
        StatusChange::Ready => {
            check(
                matches!(from, Backlog | Waiting),
                GatewayError::Conflict("only a Backlog or Waiting ticket moves to Ready"),
            )?;
            check(
                from != Waiting || open_among(tickets, &next.depends_on).is_empty(),
                GatewayError::Conflict("the ticket still waits on open tickets it depends on"),
            )?;
            ready(tickets, next, at, events);
        }
        StatusChange::Wait(on) => {
            check(
                matches!(from, Ready | Active | Review),
                GatewayError::Conflict("only a Ready, Active or Review ticket can wait"),
            )?;
            // Its review is set aside: the work is its owner's again.
            if from == Review {
                resume_owner(next, at, events);
            }
            match &on {
                WaitingOn::User => {}
                WaitingOn::Outside(reason) => validate_text("reason", reason, MAX_REASON, true)?,
                WaitingOn::Tickets(ids) => {
                    check(
                        !ids.is_empty()
                            && ids.len() <= MAX_DEPENDS_ON
                            && ids.iter().all(|t| *t != next.id && tickets.contains_key(t)),
                        GatewayError::Invalid(
                            "waiting: a ticket waits on 1–32 other tickets of the project",
                        ),
                    )?;
                    check(
                        !open_among(tickets, ids).is_empty(),
                        GatewayError::Conflict("those tickets have all closed"),
                    )?;
                }
            }
            let user = on == WaitingOn::User;
            set_status(next, Waiting, Some(on), None, at, events);
            if user {
                hold(next, Party::User, Arrival::AskedUser, None, at, events);
            }
        }
        StatusChange::Done => {
            open(next)?;
            check(
                next.kind == TicketKind::Goal || next.acceptance.iter().all(|c| c.check.is_some()),
                GatewayError::Conflict(
                    "every acceptance criterion needs its evidence before the ticket is Done",
                ),
            )?;
            set_status(next, Done, None, None, at, events);
        }
        StatusChange::Cancel { reason } => {
            open(next)?;
            validate_text("reason", &reason, MAX_REASON, true)?;
            set_status(next, Cancelled, None, Some(reason), at, events);
        }
        StatusChange::Reopen => {
            check(
                !from.is_open(),
                GatewayError::Conflict("only a closed ticket can be reopened"),
            )?;
            check(
                tickets.values().filter(|t| t.status.is_open()).count() < MAX_OPEN_PER_PROJECT,
                GatewayError::Conflict("the project already has 4,096 open tickets"),
            )?;
            ready(tickets, next, at, events);
        }
    }
    Ok(())
}

/// Move to Ready, or to Waiting on the dependencies still open; a ticket that
/// waited on the user goes back to its owner.
fn ready(tickets: &Map, next: &mut Ticket, at: u64, events: &mut Vec<TicketEvent>) {
    resume_owner(next, at, events);
    let open_deps = open_among(tickets, &next.depends_on);
    if open_deps.is_empty() {
        set_status(next, TicketStatus::Ready, None, None, at, events);
    } else {
        let waiting = Some(WaitingOn::Tickets(open_deps));
        if next.status != TicketStatus::Waiting || next.waiting != waiting {
            set_status(next, TicketStatus::Waiting, waiting, None, at, events);
        }
    }
}

/// A ticket the user was asked about returns to its owner.
fn resume_owner(next: &mut Ticket, at: u64, events: &mut Vec<TicketEvent>) {
    if next.assignee != next.owner {
        let owner = next.owner.clone();
        hold(next, owner, Arrival::Resumed, None, at, events);
    }
}

pub(super) fn hold(
    next: &mut Ticket,
    to: Party,
    how: Arrival,
    note: Option<String>,
    at: u64,
    events: &mut Vec<TicketEvent>,
) {
    if next.assignee != to {
        next.last_held = Some(LastHeld {
            from: Some(std::mem::replace(&mut next.assignee, to.clone())),
            to: to.clone(),
            how,
            at,
        });
        events.push(TicketEvent::Held { to, how, note });
    }
}

pub(super) fn set_status(
    next: &mut Ticket,
    to: TicketStatus,
    waiting: Option<WaitingOn>,
    reason: Option<String>,
    at: u64,
    events: &mut Vec<TicketEvent>,
) {
    events.push(TicketEvent::Status {
        from: next.status,
        to,
        waiting: waiting.clone(),
        reason,
    });
    next.status = to;
    next.waiting = waiting;
    next.status_since = at;
}

/// Tickets whose wait `changed` decides, after it closed or reopened:
/// tickets waiting on it with nothing left open to wait for return to Ready
/// (TKT-011), and Ready tickets that depend on it wait for it again.
/// `tickets` already holds `changed` as it now is.
fn dependents(store: &Store, tickets: &Map, changed: &Ticket, at: u64) -> Result<Vec<TicketWrite>> {
    let mut writes = vec![];
    for t in tickets.values() {
        let waits_on_it =
            matches!(&t.waiting, Some(WaitingOn::Tickets(ids)) if ids.contains(&changed.id));
        let released = !changed.status.is_open()
            && t.status == TicketStatus::Waiting
            && waits_on_it
            && matches!(&t.waiting, Some(WaitingOn::Tickets(ids)) if open_among(tickets, ids).is_empty());
        let blocked = changed.status.is_open()
            && t.status == TicketStatus::Ready
            && t.depends_on.contains(&changed.id);
        if !(released || blocked) {
            continue;
        }
        let stored = store
            .ticket(t.id)?
            .ok_or(GatewayError::NotFound("ticket: no such ticket"))?;
        let mut next = stored.ticket;
        let mut events = vec![];
        ready(tickets, &mut next, at, &mut events);
        if events.is_empty() {
            continue;
        }
        next.revision = next
            .revision
            .checked_add(1)
            .ok_or(GatewayError::Conflict("the ticket's revision is exhausted"))?;
        writes.push(TicketWrite {
            entries: entries(
                store.last_ticket_entry(next.id)? + 1,
                at,
                &Actor::Gateway,
                events,
            ),
            ticket: next,
            number: stored.number,
            new: false,
            closure: None,
            asked_from: None,
            handed_out: None,
            failure: false,
        });
    }
    Ok(writes)
}
