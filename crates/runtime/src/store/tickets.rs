//! Tickets and their history, kept in the database rather than the snapshot
//! so a project can hold thousands and clients read them in pages (TKT-092).
use super::{Result, Store};
use a206_core::{
    EventKind, Id,
    tickets::{Ticket, TicketEntry},
};
use rusqlite::{OptionalExtension, Transaction, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS tickets(id TEXT PRIMARY KEY, project TEXT NOT NULL, number INTEGER NOT NULL, open INTEGER NOT NULL, payload BLOB NOT NULL, UNIQUE(project, number));
    CREATE INDEX IF NOT EXISTS tickets_by_project ON tickets(project, open, number);
    CREATE TABLE IF NOT EXISTS ticket_numbers(project TEXT PRIMARY KEY, next INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS ticket_history(ticket TEXT NOT NULL, seq INTEGER NOT NULL, payload BLOB NOT NULL, PRIMARY KEY(ticket, seq));";

/// One ticket as the database holds it: the record and its number in its
/// project, the `<n>` of its key.
#[derive(Debug, Clone)]
pub struct Stored {
    pub ticket: Ticket,
    pub number: u64,
}

/// A ticket to write with the history entries its change appends.
pub struct TicketWrite {
    pub ticket: Ticket,
    pub number: u64,
    /// A new ticket: its number is taken, never to be reused.
    pub new: bool,
    pub entries: Vec<TicketEntry>,
}

impl Store {
    pub fn ticket(&self, id: Id) -> Result<Option<Stored>> {
        let row: Option<(Vec<u8>, u64)> = self
            .db
            .query_row(
                "SELECT payload, number FROM tickets WHERE id=?1",
                [id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        row.map(|(payload, number)| {
            Ok(Stored {
                ticket: rmp_serde::from_slice(&payload)?,
                number,
            })
        })
        .transpose()
    }

    /// A project's tickets, newest first: only open ones unless `closed`.
    pub fn project_tickets(&self, project: Id, closed: bool) -> Result<Vec<Stored>> {
        let sql = if closed {
            "SELECT payload, number FROM tickets WHERE project=?1 ORDER BY number DESC"
        } else {
            "SELECT payload, number FROM tickets WHERE project=?1 AND open=1 ORDER BY number DESC"
        };
        let mut stmt = self.db.prepare(sql)?;
        let rows = stmt.query_map([project.to_string()], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, u64>(1)?))
        })?;
        rows.map(|row| {
            let (payload, number) = row?;
            Ok(Stored {
                ticket: rmp_serde::from_slice(&payload)?,
                number,
            })
        })
        .collect()
    }

    /// Every ticket of every project, newest first: only open ones unless
    /// `closed`.
    pub fn all_tickets(&self, closed: bool) -> Result<Vec<Stored>> {
        let sql = if closed {
            "SELECT payload, number FROM tickets ORDER BY number DESC"
        } else {
            "SELECT payload, number FROM tickets WHERE open=1 ORDER BY number DESC"
        };
        let mut stmt = self.db.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, u64>(1)?))
        })?;
        rows.map(|row| {
            let (payload, number) = row?;
            Ok(Stored {
                ticket: rmp_serde::from_slice(&payload)?,
                number,
            })
        })
        .collect()
    }

    pub fn open_ticket_count(&self, project: Id) -> Result<usize> {
        Ok(self.db.query_row(
            "SELECT COUNT(*) FROM tickets WHERE project=?1 AND open=1",
            [project.to_string()],
            |row| row.get(0),
        )?)
    }

    /// The number the project's next ticket takes.
    pub fn next_ticket_number(&self, project: Id) -> Result<u64> {
        Ok(self
            .db
            .query_row(
                "SELECT next FROM ticket_numbers WHERE project=?1",
                [project.to_string()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(1))
    }

    /// Up to `limit` history entries numbered below `before`, newest first.
    pub fn ticket_history(
        &self,
        ticket: Id,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<TicketEntry>> {
        let mut stmt = self.db.prepare(
            "SELECT payload FROM ticket_history WHERE ticket=?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![ticket.to_string(), before.unwrap_or(i64::MAX as u64), limit],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        rows.map(|row| Ok(rmp_serde::from_slice(&row?)?)).collect()
    }

    /// A ticket's whole history, oldest first.
    pub fn whole_ticket_history(&self, ticket: Id) -> Result<Vec<TicketEntry>> {
        let mut stmt = self
            .db
            .prepare("SELECT payload FROM ticket_history WHERE ticket=?1 ORDER BY seq")?;
        let rows = stmt.query_map([ticket.to_string()], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|row| Ok(rmp_serde::from_slice(&row?)?)).collect()
    }

    /// The sequence number of a ticket's latest history entry, 0 for none.
    pub fn last_ticket_entry(&self, ticket: Id) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM ticket_history WHERE ticket=?1",
            [ticket.to_string()],
            |row| row.get(0),
        )?)
    }

    /// Write tickets and append their history, publishing one
    /// [`EventKind::ProjectChanged`] for each, in one transaction with the
    /// snapshot that records the events (TKT-013, INV-008).
    pub fn persist_tickets(&mut self, writes: &[TicketWrite]) -> Result<()> {
        let kinds = writes
            .iter()
            // Tickets have no event of their own until clients show them;
            // the project's notice tells clients its board changed.
            .map(|write| EventKind::ProjectChanged {
                id: write.ticket.project,
            })
            .collect();
        self.persist_with(kinds, None, writes)
    }
}

pub(super) fn write(tx: &Transaction<'_>, writes: &[TicketWrite]) -> Result<()> {
    for write in writes {
        let ticket = &write.ticket;
        let id = ticket.id.to_string();
        let project = ticket.project.to_string();
        if write.new {
            tx.execute(
                "INSERT INTO ticket_numbers(project, next) VALUES(?1, ?2) ON CONFLICT(project) DO UPDATE SET next=MAX(next, excluded.next)",
                params![project, write.number + 1],
            )?;
        }
        tx.execute(
            "INSERT INTO tickets(id, project, number, open, payload) VALUES(?1, ?2, ?3, ?4, ?5) ON CONFLICT(id) DO UPDATE SET open=excluded.open, payload=excluded.payload",
            params![
                id,
                project,
                write.number,
                ticket.status.is_open(),
                rmp_serde::to_vec_named(ticket)?
            ],
        )?;
        for entry in &write.entries {
            // A primary key collision fails the transaction: history is
            // appended, never overwritten.
            tx.execute(
                "INSERT INTO ticket_history(ticket, seq, payload) VALUES(?1, ?2, ?3)",
                params![id, entry.seq, rmp_serde::to_vec_named(entry)?],
            )?;
        }
    }
    Ok(())
}
