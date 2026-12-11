//! Triggers and their firings, kept in the database beside tickets, so a
//! firing that opens or updates a ticket is saved in the same transaction
//! as the ticket it changed (TRG-090).
use super::{Result, Store};
use a206_core::{
    EventKind, Id,
    triggers::{Firing, MAX_FIRINGS, Trigger},
};
use rusqlite::{OptionalExtension, Transaction, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS triggers(id TEXT PRIMARY KEY, project TEXT NOT NULL, payload BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS triggers_by_project ON triggers(project);
    CREATE TABLE IF NOT EXISTS trigger_firings(seq INTEGER PRIMARY KEY AUTOINCREMENT, trigger TEXT NOT NULL, firing TEXT NOT NULL UNIQUE, payload BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS trigger_firings_by_trigger ON trigger_firings(trigger, seq);";

/// A change to one trigger.
#[derive(Debug, Clone)]
pub enum TriggerWrite {
    /// Save the trigger, and its latest firing into its history.
    Save(Box<Trigger>),
    /// Remove the trigger and its history.
    Remove(Id),
}

pub(super) fn write(tx: &Transaction<'_>, writes: &[TriggerWrite]) -> Result<()> {
    for write in writes {
        match write {
            TriggerWrite::Save(trigger) => {
                let id = trigger.id.to_string();
                tx.execute(
                    "INSERT INTO triggers(id, project, payload) VALUES(?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET project=excluded.project, payload=excluded.payload",
                    params![id, trigger.project.to_string(), rmp_serde::to_vec_named(trigger)?],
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
        triggers: &[TriggerWrite],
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
                triggers,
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
