//! Triggers (TRG-001): rules that perform an action for their target agent
//! when their source fires. A clock source comes due on its schedule, read
//! by the same scheduler as jobs; an open-ticket action opens a ticket the
//! target agent owns, or comments on the one it opened last while that is
//! still open. A trigger carries no authority: each firing is checked
//! against the target agent's staffing as it is when it fires, and refused
//! with the reason when that does not allow it (TRG-002). A firing is saved
//! in the same transaction as the ticket it opened or updated (TRG-090).
use super::{
    Gateway, GatewayError, Result, check,
    tickets::{Changer, check_party, entries, staffed, stored, validate_draft},
};
use crate::{
    provider::now,
    schedule,
    store::{Store, StoredTicket, TicketWrite, TriggerWrite},
};
use a206_core::{
    Id,
    tickets::{Actor, Party, Ticket, TicketDraft, TicketEvent},
    triggers::{
        FIRED_AGAIN, Firing, FiringOutcome, MAX_TRIGGERS, Trigger, TriggerAction, TriggerAuthor,
        TriggerDraft, TriggerSource,
    },
};
use std::path::Path;

const MAX_NAME: usize = 200;
const MAX_AGENT_ID: usize = 64;

impl Gateway {
    /// See [`a206_core::Command::Triggers`].
    pub(super) fn list_triggers(&self, project: Option<Id>) -> Result<Vec<Trigger>> {
        Ok(self.lock()?.triggers(project)?)
    }

    /// See [`a206_core::Command::TriggerFirings`].
    pub(super) fn trigger_firings(&self, id: Id) -> Result<Vec<Firing>> {
        let store = self.lock()?;
        found(&store, id)?;
        Ok(store.trigger_firings(id)?)
    }

    /// Add a trigger (TRG-001). Its target must be an agent staffed on its
    /// project; whether that still holds is checked again at each firing.
    pub(super) fn add_trigger(
        &self,
        draft: TriggerDraft,
        author: TriggerAuthor,
    ) -> Result<Trigger> {
        let created = now();
        let draft = checked(draft, created)?;
        let next = first_due(&draft.source, created)?;
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        target(&store, &agents, &draft)?;
        check(
            store.trigger_count()? < MAX_TRIGGERS,
            GatewayError::Conflict("a gateway keeps at most 256 triggers; remove one first"),
        )?;
        let trigger = Trigger {
            id: Id::new_v4(),
            name: draft.name,
            project: draft.project,
            agent: draft.agent,
            source: draft.source,
            action: draft.action,
            enabled: true,
            author,
            created,
            next,
            last: None,
            opened: None,
            revision: 1,
        };
        save(&mut store, &trigger)?;
        drop(store);
        self.jobs_changed.notify_one();
        Ok(trigger)
    }

    /// See [`a206_core::Command::EditTrigger`]. The history, enabled state
    /// and author stay; a new schedule starts from now.
    pub(super) fn edit_trigger(
        &self,
        id: Id,
        expected_revision: u64,
        draft: TriggerDraft,
    ) -> Result<Trigger> {
        let at = now();
        let draft = checked(draft, at)?;
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        let mut trigger = found(&store, id)?;
        check(
            trigger.revision == expected_revision,
            GatewayError::Conflict("the trigger changed since it was read"),
        )?;
        target(&store, &agents, &draft)?;
        // Only a new schedule must still come due; an unchanged one keeps
        // when it is next due, or that it is done.
        if draft.source != trigger.source {
            let next = first_due(&draft.source, at)?;
            if trigger.enabled {
                trigger.next = next;
            }
        }
        // A ticket of another project or agent is no longer this trigger's
        // to comment on.
        if draft.project != trigger.project || draft.agent != trigger.agent {
            trigger.opened = None;
        }
        trigger.name = draft.name;
        trigger.project = draft.project;
        trigger.agent = draft.agent;
        trigger.source = draft.source;
        trigger.action = draft.action;
        trigger.revision = next_revision(&trigger)?;
        save(&mut store, &trigger)?;
        drop(store);
        self.jobs_changed.notify_one();
        Ok(trigger)
    }

    /// Enable or disable a trigger. Enabling starts its schedule from now:
    /// times passed while it was disabled are skipped.
    pub(super) fn set_trigger_enabled(&self, id: Id, enabled: bool) -> Result<Trigger> {
        let mut store = self.lock()?;
        let mut trigger = found(&store, id)?;
        trigger.next = if enabled {
            first_due(&trigger.source, now())?
        } else {
            None
        };
        trigger.enabled = enabled;
        trigger.revision = next_revision(&trigger)?;
        save(&mut store, &trigger)?;
        drop(store);
        self.jobs_changed.notify_one();
        Ok(trigger)
    }

    /// Remove a trigger and its history. What it made stays.
    pub(super) fn remove_trigger(&self, id: Id) -> Result<()> {
        let mut store = self.lock()?;
        let trigger = found(&store, id)?;
        store.persist_triggers(&[TriggerWrite::Remove(id)], &[trigger.project], &[], &[])?;
        Ok(())
    }

    /// Fire a trigger now, by hand, leaving its schedule as it is.
    pub(super) fn fire_trigger_now(&self, id: Id) -> Result<Trigger> {
        let trigger = self.fire_trigger(id, now(), None)?;
        self.tickets_changed();
        Ok(trigger)
    }

    /// Fire every enabled trigger due at `now` once, however many of its
    /// times passed since it last fired (TRG-012), and schedule its next
    /// time. Returns when the next trigger is due. Nothing fires while the
    /// gateway drains or stops.
    pub fn fire_due_triggers(&self, now: u64) -> Result<Option<u64>> {
        let Some(_work) = self.begin_background_work()? else {
            return Ok(None);
        };
        let due: Vec<(Id, u64)> = self
            .lock()?
            .triggers(None)?
            .into_iter()
            .filter(|trigger| trigger.enabled)
            .filter_map(|trigger| Some((trigger.id, trigger.next.filter(|at| *at <= now)?)))
            .collect();
        let fired = !due.is_empty();
        for (id, at) in due {
            if let Err(error) = self.fire_trigger(id, now, Some(at)) {
                crate::error::handle("fire_trigger", &error);
            }
        }
        if fired {
            self.tickets_changed();
        }
        Ok(self
            .lock()?
            .triggers(None)?
            .iter()
            .filter(|trigger| trigger.enabled)
            .filter_map(|trigger| trigger.next)
            .min())
    }

    /// Fire `id` at `at`: scheduled when `due` names the time it was due,
    /// by hand otherwise. The firing and what it changed are saved together.
    fn fire_trigger(&self, id: Id, at: u64, due: Option<u64>) -> Result<Trigger> {
        let agents = self.state_dir(a206_core::agents::DIRECTORY)?;
        let mut store = self.lock()?;
        let mut trigger = found(&store, id)?;
        if let Some(due) = due {
            // Fired already, or changed since it was found due.
            if !trigger.enabled || trigger.next != Some(due) {
                return Ok(trigger);
            }
            match schedule_after(&trigger.source, at) {
                Ok(next) => {
                    trigger.next = next;
                    trigger.enabled = next.is_some();
                }
                // A schedule that stopped resolving (a time zone removed from
                // the system) is paused with the reason, never retried blindly.
                Err(error) => {
                    trigger.next = None;
                    trigger.enabled = false;
                    let report = crate::error::handle("fire_trigger", &error);
                    return self.finish(
                        &mut store,
                        trigger,
                        at,
                        Some(due),
                        FiringOutcome::Refused(report),
                    );
                }
            }
        }
        let firing = Firing {
            id: Id::new_v4(),
            at,
            due,
            by_hand: due.is_none(),
            outcome: FiringOutcome::Running,
            ended: None,
        };
        // The target agent's staffing decides, as it is now (TRG-002).
        let allowed = check_party(
            &store,
            &agents,
            trigger.project,
            &Party::Agent(trigger.agent.clone()),
        );
        if let Err(error) = allowed {
            let report = crate::error::handle("fire_trigger", &error);
            return self.finish(&mut store, trigger, at, due, FiringOutcome::Refused(report));
        }
        let TriggerAction::OpenTicket { template, coalesce } = trigger.action.clone();
        // While the ticket it opened last is open, a coalescing trigger
        // comments on it; once it closed or is gone, it opens another.
        if let Some(ticket) = trigger.opened.filter(|_| coalesce)
            && let Ok(StoredTicket { ticket, number }) = stored(&store, ticket)
            && ticket.status.is_open()
        {
            return comment(&mut store, trigger, firing, ticket, number);
        }
        let draft = TicketDraft {
            project: trigger.project,
            kind: template.kind,
            title: template.title,
            brief: template.brief,
            acceptance: template.acceptance,
            priority: template.priority,
            owner: Party::Agent(trigger.agent.clone()),
            parent: template.parent,
            depends_on: Default::default(),
            links: template.links,
            backlog: false,
        };
        let mut saved = None;
        let opened = self.open_ticket_locked(
            &mut store,
            &agents,
            &Changer::Trigger(trigger.id),
            draft,
            None,
            |ticket: &Ticket| {
                let mut next = trigger.clone();
                next.opened = Some(ticket.id);
                next.last = Some(Firing {
                    outcome: FiringOutcome::Opened { ticket: ticket.id },
                    ended: Some(at),
                    ..firing.clone()
                });
                saved = Some(next.clone());
                vec![TriggerWrite::Save(Box::new(next))]
            },
        );
        match (opened, saved) {
            (Ok(_), Some(saved)) => Ok(saved),
            (Ok(_), None) => Err(GatewayError::Invalid("the trigger's ticket was not saved")),
            (Err(error), _) => {
                let report = crate::error::handle("fire_trigger", &error);
                self.finish(&mut store, trigger, at, due, FiringOutcome::Refused(report))
            }
        }
    }

    /// Save a firing that ended without changing a ticket.
    fn finish(
        &self,
        store: &mut Store,
        mut trigger: Trigger,
        at: u64,
        due: Option<u64>,
        outcome: FiringOutcome,
    ) -> Result<Trigger> {
        trigger.last = Some(Firing {
            id: Id::new_v4(),
            at,
            due,
            by_hand: due.is_none(),
            outcome,
            ended: Some(at),
        });
        save(store, &trigger)?;
        Ok(trigger)
    }
}

/// Comment on `ticket`, the open ticket `trigger` opened last, and wake the
/// agent working it (TRG-072), saving the firing with it.
fn comment(
    store: &mut Store,
    mut trigger: Trigger,
    firing: Firing,
    ticket: Ticket,
    number: u64,
) -> Result<Trigger> {
    let mut next = ticket.clone();
    next.revision = next
        .revision
        .checked_add(1)
        .ok_or(GatewayError::Conflict("the ticket's revision is exhausted"))?;
    let first = store.last_ticket_entry(ticket.id)? + 1;
    let text = format!("{FIRED_AGAIN}{}", trigger.name);
    let written = entries(
        first,
        firing.at,
        &Actor::Gateway,
        vec![TicketEvent::Comment(text)],
    );
    let wakes: Vec<_> =
        super::ticket_work::wake_for(&next, &Actor::Gateway, &written, &|id| id.to_string())
            .into_iter()
            .collect();
    trigger.last = Some(Firing {
        outcome: FiringOutcome::Updated { ticket: ticket.id },
        ended: Some(firing.at),
        ..firing
    });
    let write = TicketWrite {
        entries: written,
        ticket: next,
        number,
        new: false,
        closure: None,
        asked_from: None,
    };
    store.persist_triggers(
        &[TriggerWrite::Save(Box::new(trigger.clone()))],
        &[trigger.project],
        std::slice::from_ref(&write),
        &wakes,
    )?;
    Ok(trigger)
}

fn save(store: &mut Store, trigger: &Trigger) -> Result<()> {
    store.persist_triggers(
        &[TriggerWrite::Save(Box::new(trigger.clone()))],
        &[trigger.project],
        &[],
        &[],
    )?;
    Ok(())
}

fn found(store: &Store, id: Id) -> Result<Trigger> {
    store
        .trigger(id)?
        .ok_or(GatewayError::NotFound("trigger: no such trigger"))
}

fn next_revision(trigger: &Trigger) -> Result<u64> {
    trigger
        .revision
        .checked_add(1)
        .ok_or(GatewayError::Conflict(
            "the trigger's revision is exhausted",
        ))
}

/// The draft with its name trimmed and its schedule resolved against
/// `now`; refused when out of bounds.
fn checked(mut draft: TriggerDraft, now: u64) -> Result<TriggerDraft> {
    draft.name = draft.name.trim().to_owned();
    check(
        !draft.name.is_empty() && draft.name.len() <= MAX_NAME,
        GatewayError::Invalid("name: a trigger name is 1–200 bytes"),
    )?;
    check(
        !draft.agent.is_empty() && draft.agent.len() <= MAX_AGENT_ID,
        GatewayError::Invalid("agent: an agent id is 1–64 bytes"),
    )?;
    let TriggerAction::OpenTicket { template, .. } = &draft.action;
    validate_draft(&TicketDraft {
        project: draft.project,
        kind: template.kind,
        title: template.title.clone(),
        brief: template.brief.clone(),
        acceptance: template.acceptance.clone(),
        priority: template.priority,
        owner: Party::Agent(draft.agent.clone()),
        parent: template.parent,
        depends_on: Default::default(),
        links: template.links.clone(),
        backlog: false,
    })?;
    // Relative schedules count from now by this clock, not the client's.
    draft.source = match draft.source {
        TriggerSource::Clock { schedule } => TriggerSource::Clock {
            schedule: schedule::resolve(schedule, now)?,
        },
    };
    Ok(draft)
}

/// The project exists, and the target agent exists and is staffed on it.
fn target(store: &Store, agents: &Path, draft: &TriggerDraft) -> Result<()> {
    check(
        store.state.projects.iter().any(|p| p.id == draft.project),
        GatewayError::NotFound("project: no such project"),
    )?;
    crate::agents::find(agents, &draft.agent)?;
    check(
        staffed(store, draft.project, &draft.agent),
        GatewayError::Conflict("the agent is not staffed on the trigger's project"),
    )?;
    let TriggerAction::OpenTicket { template, .. } = &draft.action;
    if let Some(parent) = template.parent {
        let StoredTicket { ticket, .. } = stored(store, parent)?;
        check(
            ticket.project == draft.project,
            GatewayError::Invalid("parent: the parent is a ticket of the trigger's project"),
        )?;
    }
    Ok(())
}

fn first_due(source: &TriggerSource, now: u64) -> Result<Option<u64>> {
    match source {
        TriggerSource::Clock { schedule } => Ok(Some(schedule::first(schedule, now)?)),
    }
}

fn schedule_after(source: &TriggerSource, now: u64) -> Result<Option<u64>> {
    match source {
        TriggerSource::Clock { schedule } => Ok(schedule::next_after(schedule, now)?),
    }
}
