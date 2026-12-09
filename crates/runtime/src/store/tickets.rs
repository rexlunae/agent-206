//! Tickets and their history, kept in the database rather than the snapshot
//! so a project can hold thousands and clients read them in pages (TKT-092).
use super::{Result, Store};
use a206_core::{
    EventKind, Id,
    tickets::{Party, Ticket, TicketEntry, TicketSummary},
};
use rusqlite::{OptionalExtension, Transaction, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS tickets(id TEXT PRIMARY KEY, project TEXT NOT NULL, number INTEGER NOT NULL, open INTEGER NOT NULL, parent TEXT, owner TEXT NOT NULL, assignee TEXT NOT NULL, status_since INTEGER NOT NULL, summary BLOB NOT NULL, payload BLOB NOT NULL, UNIQUE(project, number));
    CREATE INDEX IF NOT EXISTS tickets_by_project ON tickets(project, open, number);
    CREATE INDEX IF NOT EXISTS tickets_by_parent ON tickets(parent);
    CREATE INDEX IF NOT EXISTS tickets_by_owner ON tickets(owner, open, status_since);
    CREATE INDEX IF NOT EXISTS tickets_by_assignee ON tickets(assignee, open);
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

/// How an owner or assignee is indexed.
pub fn party_column(party: &Party) -> String {
    match party {
        Party::User => "user".to_owned(),
        Party::Agent(id) => format!("agent:{id}"),
    }
}

/// One page of a project's tickets, newest first.
pub struct Page {
    pub tickets: Vec<TicketSummary>,
    /// Whether more tickets match below the last one.
    pub more: bool,
}

fn summaries(
    stmt: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<TicketSummary>> {
    let rows = stmt.query_map(params, |row| row.get::<_, Vec<u8>>(0))?;
    rows.map(|row| Ok(rmp_serde::from_slice(&row?)?)).collect()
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

    /// Up to `limit` of a project's tickets numbered below `before`, newest
    /// first, that `keep` accepts; only open ones unless `closed`. Rows are
    /// read one at a time and a ticket's full record is decoded only when
    /// `keep` asks for it, so a page stops as soon as it is full.
    pub fn ticket_page(
        &self,
        project: Id,
        closed: bool,
        before: Option<u64>,
        limit: usize,
        mut keep: impl FnMut(&TicketSummary, &dyn Fn() -> Result<Ticket>) -> Result<bool>,
    ) -> Result<Page> {
        let mut stmt = self.db.prepare(
            "SELECT summary, payload FROM tickets WHERE project=?1 AND (?2 OR open=1) AND number < ?3 ORDER BY number DESC",
        )?;
        let mut rows = stmt.query(params![
            project.to_string(),
            closed,
            before.unwrap_or(i64::MAX as u64)
        ])?;
        let mut tickets = Vec::with_capacity(limit);
        while let Some(row) = rows.next()? {
            let summary: TicketSummary = rmp_serde::from_slice(&row.get::<_, Vec<u8>>(0)?)?;
            let full =
                || -> Result<Ticket> { Ok(rmp_serde::from_slice(&row.get::<_, Vec<u8>>(1)?)?) };
            if !keep(&summary, &full)? {
                continue;
            }
            if tickets.len() == limit {
                return Ok(Page {
                    tickets,
                    more: true,
                });
            }
            tickets.push(summary);
        }
        Ok(Page {
            tickets,
            more: false,
        })
    }

    /// Every ticket of a project, open and closed, as summaries: enough to
    /// check parents, dependencies and what waits on what.
    pub fn project_summaries(&self, project: Id) -> Result<Vec<TicketSummary>> {
        let mut stmt = self
            .db
            .prepare("SELECT summary FROM tickets WHERE project=?1")?;
        summaries(&mut stmt, [project.to_string()])
    }

    /// A ticket's children.
    pub fn ticket_children(&self, parent: Id) -> Result<Vec<TicketSummary>> {
        let mut stmt = self
            .db
            .prepare("SELECT summary FROM tickets WHERE parent=?1")?;
        summaries(&mut stmt, [parent.to_string()])
    }

    /// Open tickets `party` owns or holds, across projects.
    pub fn open_tickets_of(&self, party: &Party) -> Result<Vec<TicketSummary>> {
        let mut stmt = self
            .db
            .prepare("SELECT summary FROM tickets WHERE open=1 AND (owner=?1 OR assignee=?1)")?;
        summaries(&mut stmt, [party_column(party)])
    }

    /// The `limit` closed tickets `party` owns that closed most recently.
    pub fn closed_tickets_of(&self, party: &Party, limit: usize) -> Result<Vec<TicketSummary>> {
        let mut stmt = self.db.prepare(
            "SELECT summary FROM tickets WHERE open=0 AND owner=?1 ORDER BY status_since DESC LIMIT ?2",
        )?;
        summaries(&mut stmt, params![party_column(party), limit])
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
            "INSERT INTO tickets(id, project, number, open, parent, owner, assignee, status_since, summary, payload) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ON CONFLICT(id) DO UPDATE SET open=excluded.open, parent=excluded.parent, owner=excluded.owner, assignee=excluded.assignee, status_since=excluded.status_since, summary=excluded.summary, payload=excluded.payload",
            params![
                id,
                project,
                write.number,
                ticket.status.is_open(),
                ticket.parent.map(|parent| parent.to_string()),
                party_column(&ticket.owner),
                party_column(&ticket.assignee),
                ticket.status_since,
                rmp_serde::to_vec_named(&TicketSummary::of(ticket, write.number))?,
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
