//! Triggers and their firings, kept in the database beside tickets, so a
//! firing that opens or updates a ticket is saved in the same transaction
//! as the ticket it changed (TRG-090).
use super::{Result, Store};
use a206_core::{
    EventKind, Id,
    tickets::{Actor, Ticket, TicketEvent},
    triggers::{Firing, MAX_FIRINGS, TicketChangeKind, Trigger},
};
use rusqlite::{OptionalExtension, Transaction, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS triggers(id TEXT PRIMARY KEY, project TEXT NOT NULL, payload BLOB NOT NULL, after INTEGER NOT NULL DEFAULT 0);
    CREATE INDEX IF NOT EXISTS triggers_by_project ON triggers(project);
    CREATE TABLE IF NOT EXISTS trigger_firings(seq INTEGER PRIMARY KEY AUTOINCREMENT, trigger TEXT NOT NULL, firing TEXT NOT NULL UNIQUE, payload BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS trigger_firings_by_trigger ON trigger_firings(trigger, seq);
    CREATE TABLE IF NOT EXISTS ticket_changes(n INTEGER PRIMARY KEY AUTOINCREMENT, payload BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS ticket_chains(ticket TEXT PRIMARY KEY, chain BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS ticket_changes_fired(n INTEGER NOT NULL, trigger TEXT NOT NULL, PRIMARY KEY(n, trigger));";

/// Bring a database made before triggers kept a cutoff up to date: the
/// column starts at 0, so such a trigger answers every change still queued.
pub(super) fn migrate(db: &rusqlite::Connection) -> Result<()> {
    let has_after: bool = db.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('triggers') WHERE name='after'",
        [],
        |row| row.get(0),
    )?;
    if !has_after {
        db.execute_batch("ALTER TABLE triggers ADD COLUMN after INTEGER NOT NULL DEFAULT 0;")?;
    }
    Ok(())
}

/// Settle what a restart interrupted (TRG-091): a firing still running, or
/// a reply still being posted, ends `Unrecorded`, both as a trigger's latest
/// firing and in its history. Nothing is sent again.
pub(super) fn unrecorded(db: &rusqlite::Connection) -> Result<()> {
    use a206_core::{schedule::Delivery, triggers::FiringOutcome};
    let settle = |firing: &mut Firing| {
        let mut changed = false;
        if firing.outcome == FiringOutcome::Running {
            firing.outcome = FiringOutcome::Unrecorded;
            changed = true;
        }
        if firing.delivery == Some(Delivery::Posting) {
            firing.delivery = Some(Delivery::Unrecorded);
            changed = true;
        }
        changed
    };
    let rows = db
        .prepare("SELECT id, payload FROM triggers")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, payload) in rows {
        let mut trigger: Trigger = rmp_serde::from_slice(&payload)?;
        if trigger.last.as_mut().is_some_and(settle) {
            db.execute(
                "UPDATE triggers SET payload=?1 WHERE id=?2",
                params![rmp_serde::to_vec_named(&trigger)?, id],
            )?;
        }
    }
    let rows = db
        .prepare("SELECT seq, payload FROM trigger_firings")?
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (seq, payload) in rows {
        let mut firing: Firing = rmp_serde::from_slice(&payload)?;
        if settle(&mut firing) {
            db.execute(
                "UPDATE trigger_firings SET payload=?1 WHERE seq=?2",
                params![rmp_serde::to_vec_named(&firing)?, seq],
            )?;
        }
    }
    Ok(())
}

/// A ticket change waiting for ticket-event triggers to look at it
/// (TRG-040), queued in the transaction that made it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct QueuedChange {
    /// The ticket as the change left it.
    pub ticket: Ticket,
    pub changes: Vec<TicketChangeKind>,
    pub by: Actor,
    /// The ticket-event triggers whose firings led to this change, first
    /// to last (TRG-041); empty when none did.
    pub chain: Vec<Id>,
}

/// What a trigger's firing saves with the tickets it changed.
#[derive(Debug, Clone, Default)]
pub struct Fired {
    pub writes: Vec<TriggerWrite>,
    /// The chain of ticket-event firings that led to this one, ending with
    /// it, which the changes it makes carry on.
    pub chain: Vec<Id>,
    /// The queued change this firing answers, with the trigger, noted so a
    /// trigger fires once for it.
    pub answers: Option<(i64, Id)>,
}

/// How `entries` change a ticket, as ticket-event triggers see it. A new
/// ticket only opens: the status entry that records where it starts is no
/// move.
fn change_kinds(entries: &[a206_core::tickets::TicketEntry], new: bool) -> Vec<TicketChangeKind> {
    let mut kinds = vec![];
    for entry in entries {
        match &entry.event {
            TicketEvent::Opened => kinds.push(TicketChangeKind::Opened),
            TicketEvent::Status { .. } if new => {}
            TicketEvent::Status { to, .. } => {
                kinds.push(TicketChangeKind::StatusChanged(*to));
                if !to.is_open() {
                    kinds.push(TicketChangeKind::Closed);
                }
            }
            TicketEvent::Comment(_) => kinds.push(TicketChangeKind::Commented),
            _ => {}
        }
    }
    kinds.sort();
    kinds.dedup();
    kinds
}

/// Queue the changes `writes` make for ticket-event triggers, carrying
/// `chain`. A ticket a chain of firings opened or commented on keeps the
/// longest such chain, so a change the gateway or an agent makes to it
/// later (its start, a run's outcome comment, a handoff, a close) carries
/// the chain on and a loop through it still ends (TRG-041). A firing's
/// writes carry its own `chain`, empty for one no ticket change caused, and
/// the user's own change starts afresh.
pub(super) fn queue_changes(
    tx: &Transaction<'_>,
    writes: &[super::tickets::TicketWrite],
    chain: Option<&[Id]>,
) -> Result<()> {
    let fired = chain;
    let chain = chain.unwrap_or_default();
    for write in writes {
        let id = write.ticket.id.to_string();
        let kept: Vec<Id> = match tx
            .query_row(
                "SELECT chain FROM ticket_chains WHERE ticket=?1",
                [&id],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
        {
            Some(kept) => rmp_serde::from_slice(&kept)?,
            None => vec![],
        };
        if chain.len() > kept.len() {
            tx.execute(
                "INSERT OR REPLACE INTO ticket_chains(ticket, chain) VALUES(?1, ?2)",
                params![id, rmp_serde::to_vec_named(chain)?],
            )?;
        }
        let changes = change_kinds(&write.entries, write.new);
        let Some(by) = write.entries.first().map(|entry| entry.by.clone()) else {
            continue;
        };
        if changes.is_empty() {
            continue;
        }
        let chain = if let Some(chain) = fired {
            chain.to_vec()
        } else if by == Actor::User {
            vec![]
        } else {
            kept
        };
        let queued = QueuedChange {
            ticket: write.ticket.clone(),
            changes,
            by,
            chain,
        };
        tx.execute(
            "INSERT INTO ticket_changes(payload) VALUES(?1)",
            [rmp_serde::to_vec_named(&queued)?],
        )?;
    }
    Ok(())
}

pub(super) fn note_answered(tx: &Transaction<'_>, answers: Option<(i64, Id)>) -> Result<()> {
    if let Some((n, trigger)) = answers {
        tx.execute(
            "INSERT OR IGNORE INTO ticket_changes_fired(n, trigger) VALUES(?1, ?2)",
            params![n, trigger.to_string()],
        )?;
    }
    Ok(())
}

/// A change to one trigger.
#[derive(Debug, Clone)]
pub enum TriggerWrite {
    /// Save the trigger, and its latest firing into its history.
    Save(Box<Trigger>),
    /// Remove the trigger and its history.
    Remove(Id),
    /// Save a firing of `trigger` into its history alone: one that ended
    /// after a newer firing became the trigger's latest.
    Firing { trigger: Id, firing: Box<Firing> },
}

pub(super) fn write(tx: &Transaction<'_>, writes: &[TriggerWrite]) -> Result<()> {
    for write in writes {
        match write {
            TriggerWrite::Save(trigger) => {
                let id = trigger.id.to_string();
                let before: Option<(Vec<u8>, i64)> = tx
                    .query_row(
                        "SELECT payload, after FROM triggers WHERE id=?1",
                        [&id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                // A trigger answers only ticket changes made while it was
                // enabled as it is now: one that is new, enabled again or
                // given another source or project skips those queued before.
                let after = match before {
                    Some((old, after)) => {
                        let old: Trigger = rmp_serde::from_slice(&old)?;
                        let renewed = (!old.enabled && trigger.enabled)
                            || old.source != trigger.source
                            || old.project != trigger.project;
                        (!renewed).then_some(after)
                    }
                    None => None,
                };
                let after = match after {
                    Some(after) => after,
                    None => tx
                        .query_row(
                            "SELECT seq FROM sqlite_sequence WHERE name='ticket_changes'",
                            [],
                            |row| row.get(0),
                        )
                        .optional()?
                        .unwrap_or(0),
                };
                tx.execute(
                    "INSERT INTO triggers(id, project, payload, after) VALUES(?1, ?2, ?3, ?4) ON CONFLICT(id) DO UPDATE SET project=excluded.project, payload=excluded.payload, after=excluded.after",
                    params![id, trigger.project.to_string(), rmp_serde::to_vec_named(trigger)?, after],
                )?;
                if let Some(firing) = &trigger.last {
                    tx.execute(
                        "INSERT INTO trigger_firings(trigger, firing, payload) VALUES(?1, ?2, ?3) ON CONFLICT(firing) DO UPDATE SET payload=excluded.payload",
                        params![id, firing.id.to_string(), rmp_serde::to_vec_named(firing)?],
                    )?;
                    tx.execute(
                        "DELETE FROM trigger_firings WHERE trigger=?1 AND seq NOT IN (SELECT seq FROM trigger_firings WHERE trigger=?1 ORDER BY seq DESC LIMIT ?2)",
                        params![id, MAX_FIRINGS],
                    )?;
                }
            }
            TriggerWrite::Firing { trigger, firing } => {
                tx.execute(
                    "UPDATE trigger_firings SET payload=?1 WHERE trigger=?2 AND firing=?3",
                    params![
                        rmp_serde::to_vec_named(firing)?,
                        trigger.to_string(),
                        firing.id.to_string()
                    ],
                )?;
            }
            TriggerWrite::Remove(id) => {
                let id = id.to_string();
                tx.execute("DELETE FROM triggers WHERE id=?1", [&id])?;
                tx.execute("DELETE FROM trigger_firings WHERE trigger=?1", [&id])?;
            }
        }
    }
    Ok(())
}

fn decode(
    rows: rusqlite::MappedRows<'_, impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<Vec<u8>>>,
) -> Result<Vec<Trigger>> {
    let mut found = vec![];
    for row in rows {
        found.push(rmp_serde::from_slice(&row?)?);
    }
    Ok(found)
}

impl Store {
    /// Save trigger changes and ticket changes in one transaction,
    /// publishing that each trigger's and ticket's project changed.
    pub fn persist_triggers(
        &mut self,
        fired: &Fired,
        projects: &[Id],
        tickets: &[super::tickets::TicketWrite],
        queue: &[super::tickets::Wake],
    ) -> Result<()> {
        let mut kinds: Vec<EventKind> = vec![];
        for project in projects
            .iter()
            .copied()
            .chain(tickets.iter().map(|write| write.ticket.project))
        {
            let kind = EventKind::ProjectChanged { id: project };
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        self.persist_with(
            kinds,
            None,
            &super::tickets::Batch {
                writes: tickets,
                queue,
                fired: Some(fired),
                ..super::tickets::Batch::default()
            },
        )
    }

    /// Every trigger, or those of `project`, oldest first.
    pub fn triggers(&self, project: Option<Id>) -> Result<Vec<Trigger>> {
        let mut found = match project {
            Some(project) => {
                let mut stmt = self
                    .db
                    .prepare("SELECT payload FROM triggers WHERE project=?1")?;
                decode(stmt.query_map([project.to_string()], |row| row.get(0))?)?
            }
            None => {
                let mut stmt = self.db.prepare("SELECT payload FROM triggers")?;
                decode(stmt.query_map([], |row| row.get(0))?)?
            }
        };
        found.sort_by(|a, b| a.created.cmp(&b.created).then(a.id.cmp(&b.id)));
        Ok(found)
    }

    pub fn trigger(&self, id: Id) -> Result<Option<Trigger>> {
        let payload: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT payload FROM triggers WHERE id=?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(payload.map(|p| rmp_serde::from_slice(&p)).transpose()?)
    }

    /// The last queued ticket change a trigger does not answer, because it
    /// was queued before the trigger was enabled as it is now.
    pub fn trigger_cutoff(&self, id: Id) -> Result<i64> {
        Ok(self
            .db
            .query_row(
                "SELECT after FROM triggers WHERE id=?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(i64::MAX))
    }

    pub fn trigger_count(&self) -> Result<usize> {
        let count: i64 = self
            .db
            .query_row("SELECT COUNT(*) FROM triggers", [], |row| row.get(0))?;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// A trigger's latest firings, newest first.
    pub fn trigger_firings(&self, id: Id) -> Result<Vec<Firing>> {
        let mut stmt = self.db.prepare(
            "SELECT payload FROM trigger_firings WHERE trigger=?1 ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![id.to_string(), MAX_FIRINGS], |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        let mut found = vec![];
        for row in rows {
            found.push(rmp_serde::from_slice(&row?)?);
        }
        Ok(found)
    }
}

impl Store {
    /// The oldest ticket changes waiting for ticket-event triggers, each
    /// with the triggers that already answered it.
    pub fn queued_ticket_changes(
        &self,
        limit: u32,
    ) -> Result<Vec<(i64, QueuedChange, std::collections::BTreeSet<Id>)>> {
        let mut stmt = self
            .db
            .prepare("SELECT n, payload FROM ticket_changes ORDER BY n LIMIT ?1")?;
        let rows = stmt.query_map([limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut found = vec![];
        for row in rows {
            let (n, payload) = row?;
            let mut answered = std::collections::BTreeSet::new();
            let mut done = self
                .db
                .prepare("SELECT trigger FROM ticket_changes_fired WHERE n=?1")?;
            for trigger in done.query_map([n], |row| row.get::<_, String>(0))? {
                if let Ok(id) = trigger?.parse() {
                    answered.insert(id);
                }
            }
            found.push((n, rmp_serde::from_slice(&payload)?, answered));
        }
        Ok(found)
    }

    /// Forget a queued ticket change every trigger has answered.
    pub fn forget_ticket_change(&mut self, n: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM ticket_changes WHERE n=?1", [n])?;
        tx.execute("DELETE FROM ticket_changes_fired WHERE n=?1", [n])?;
        tx.commit()?;
        Ok(())
    }
}
