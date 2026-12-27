//! Tickets and their history, kept in the database rather than the snapshot
//! so a project can hold thousands and clients read them in pages (TKT-092).
use super::{Result, Store};
use a206_core::{
    EventKind, Id,
    tickets::{
        Actor, Party, Requester, Ticket, TicketEntry, TicketEvent, TicketStatus, TicketSummary,
    },
};
use rusqlite::{OptionalExtension, Transaction, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS tickets(id TEXT PRIMARY KEY, project TEXT NOT NULL, number INTEGER NOT NULL, open INTEGER NOT NULL, parent TEXT, owner TEXT NOT NULL, assignee TEXT NOT NULL, status_since INTEGER NOT NULL, summary BLOB NOT NULL, payload BLOB NOT NULL, UNIQUE(project, number));
    CREATE INDEX IF NOT EXISTS tickets_by_project ON tickets(project, open, number);
    CREATE INDEX IF NOT EXISTS tickets_by_parent ON tickets(parent);
    CREATE INDEX IF NOT EXISTS tickets_by_owner ON tickets(owner, open, status_since);
    CREATE INDEX IF NOT EXISTS tickets_by_assignee ON tickets(assignee, open);
    CREATE TABLE IF NOT EXISTS ticket_numbers(project TEXT PRIMARY KEY, next INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS ticket_history(ticket TEXT NOT NULL, seq INTEGER NOT NULL, payload BLOB NOT NULL, PRIMARY KEY(ticket, seq));
    CREATE TABLE IF NOT EXISTS ticket_closures(ticket TEXT PRIMARY KEY, closure TEXT NOT NULL, leases_ended INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS ticket_wakes(n INTEGER PRIMARY KEY, ticket TEXT NOT NULL, payload BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS ticket_wakes_by_ticket ON ticket_wakes(ticket);
    CREATE TABLE IF NOT EXISTS ticket_requesters(ticket TEXT PRIMARY KEY, agent TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS ticket_requesters_by_agent ON ticket_requesters(agent);
    CREATE TABLE IF NOT EXISTS ticket_reviews(ticket TEXT PRIMARY KEY, sent INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS ticket_asking(ticket TEXT PRIMARY KEY, asking TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS ticket_handed_out(ticket TEXT PRIMARY KEY, agent TEXT NOT NULL, working TEXT NOT NULL);";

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
    /// The closure this write begins, for a change that closes the ticket.
    /// It is recorded in the same transaction, unconfirmed; writing the
    /// ticket open ends any closure it had.
    pub closure: Option<Id>,
    /// For a new ticket an agent opened while working another: that
    /// ticket, which is woken when this one closes (TKT-054).
    pub asked_from: Option<Id>,
    /// A manager handed the ticket out, to an agent of its team, while
    /// working another: told on that one when this one changes status
    /// (AGT-094).
    pub handed_out: Option<HandedOut>,
    /// The write sends the ticket to the user because a run working it
    /// failed, for watchers of failures (TKT-080).
    pub failure: bool,
}

/// A manager that handed a ticket out, and the ticket it worked when it
/// did, on which it hears of the handed-out ticket's status (AGT-094).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandedOut {
    pub agent: String,
    pub working: Id,
}

/// News for the agent working a ticket, about something someone else did,
/// waiting to be sent into its conversation (AGT-042).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Wake {
    pub ticket: Id,
    /// The agent that held the ticket, Active, in `conversation` when the
    /// news was queued; sent only while that still holds.
    pub agent: String,
    pub conversation: Id,
    pub text: String,
}

/// What a persist writes besides the snapshot: tickets with their history,
/// news queued for agents, and news sent (by the numbers
/// [`Store::wakes_of`] gave), all in its one transaction.
#[derive(Default)]
pub struct Batch<'a> {
    pub writes: &'a [TicketWrite],
    pub queue: &'a [Wake],
    pub sent: &'a [i64],
    /// Reviews started: each ticket, with the history entry that sent it
    /// for the review its reviewer's run now works.
    pub reviews: &'a [(Id, u64)],
    /// The trigger firing that made these changes, saved with them
    /// (TRG-090).
    pub fired: Option<&'a super::triggers::Fired>,
    /// A pairing with another gateway made or ended.
    pub pairing: Option<super::peers::Change<'a>>,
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

    /// The ticket of `project` numbered `number`, the `<n>` of its key.
    pub fn ticket_numbered(&self, project: Id, number: u64) -> Result<Option<Stored>> {
        // No ticket is numbered past what SQLite stores.
        let Ok(stored_as) = i64::try_from(number) else {
            return Ok(None);
        };
        let row: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT payload FROM tickets WHERE project=?1 AND number=?2",
                params![project.to_string(), stored_as],
                |row| row.get(0),
            )
            .optional()?;
        row.map(|payload| {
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
    /// The newest tickets, at most 64, an agent opened while working
    /// `asking` (TKT-054).
    pub fn tickets_asked_from(&self, asking: Id) -> Result<Vec<TicketSummary>> {
        let mut stmt = self.db.prepare(
            "SELECT t.summary FROM ticket_asking a JOIN tickets t ON t.id=a.ticket \
             WHERE a.asking=?1 ORDER BY a.rowid DESC LIMIT 64",
        )?;
        summaries(&mut stmt, [asking.to_string()])
    }

    pub fn ticket_children(&self, parent: Id) -> Result<Vec<TicketSummary>> {
        let mut stmt = self
            .db
            .prepare("SELECT summary FROM tickets WHERE parent=?1")?;
        summaries(&mut stmt, [parent.to_string()])
    }

    /// Record that the broker ended the ticket's leases during `closure`;
    /// nothing changes once a later closure or a reopen replaced it.
    pub fn confirm_ticket_closure(&self, ticket: Id, closure: Id) -> Result<()> {
        self.db.execute(
            "UPDATE ticket_closures SET leases_ended=1 WHERE ticket=?1 AND closure=?2",
            params![ticket.to_string(), closure.to_string()],
        )?;
        Ok(())
    }

    /// Whether the broker ended the ticket's leases during its current
    /// closure.
    pub fn ticket_closure_confirmed(&self, ticket: Id) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT leases_ended FROM ticket_closures WHERE ticket=?1",
                [ticket.to_string()],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// The open ticket agent `agent` holds and works in `conversation`, the
    /// conversation the ticket records for it (TKT-020); credentials it
    /// borrowed for that ticket are spent there (AUTH-085).
    pub fn open_ticket_worked_in(&self, agent: &str, conversation: Id) -> Result<Option<Id>> {
        let mut stmt = self
            .db
            .prepare("SELECT payload FROM tickets WHERE open=1 AND assignee=?1")?;
        let rows = stmt.query_map([party_column(&Party::Agent(agent.to_owned()))], |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        for row in rows {
            let ticket: Ticket = rmp_serde::from_slice(&row?)?;
            if ticket.conversations.get(agent) == Some(&conversation) {
                return Ok(Some(ticket.id));
            }
        }
        Ok(None)
    }

    /// Whether any open ticket records `conversation` as one of its working
    /// conversations (TKT-020). Used to refuse deleting a conversation that
    /// open ticket work still depends on.
    pub fn has_open_ticket_for_conversation(&self, conversation: Id) -> Result<bool> {
        let mut stmt = self
            .db
            .prepare("SELECT payload FROM tickets WHERE open=1")?;
        let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let ticket: Ticket = rmp_serde::from_slice(&row?)?;
            if ticket.conversations.values().any(|&c| c == conversation) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Open tickets that are `status` and assigned to an agent.
    pub fn agent_tickets_in(&self, status: a206_core::tickets::TicketStatus) -> Result<Vec<Id>> {
        let mut stmt = self
            .db
            .prepare("SELECT summary FROM tickets WHERE open=1 AND assignee LIKE 'agent:%'")?;
        Ok(summaries(&mut stmt, [])?
            .into_iter()
            .filter(|s| s.status == status)
            .map(|s| s.id)
            .collect())
    }

    /// The agents assigned an open ticket that is Ready (AGT-041), or that
    /// they review (TKT-051).
    pub fn agents_holding_ready_tickets(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .db
            .prepare("SELECT summary FROM tickets WHERE open=1 AND assignee LIKE 'agent:%'")?;
        let mut agents = std::collections::BTreeSet::new();
        for summary in summaries(&mut stmt, [])? {
            if matches!(
                summary.status,
                a206_core::tickets::TicketStatus::Ready | a206_core::tickets::TicketStatus::Review
            ) && let Party::Agent(agent) = summary.assignee
            {
                agents.insert(agent);
            }
        }
        Ok(agents.into_iter().collect())
    }

    pub fn open_tickets_of(&self, party: &Party) -> Result<Vec<TicketSummary>> {
        let mut stmt = self
            .db
            .prepare("SELECT summary FROM tickets WHERE open=1 AND (owner=?1 OR assignee=?1)")?;
        summaries(&mut stmt, [party_column(party)])
    }

    /// The open tickets the user has to act on, the latest first, as many as
    /// take `room` bytes.
    pub fn tickets_for_user(&self, mut room: usize) -> Result<Vec<TicketSummary>> {
        let mut stmt = self.db.prepare(
            "SELECT summary FROM tickets WHERE open=1 AND assignee=?1 ORDER BY status_since DESC, number DESC",
        )?;
        let mut rows = stmt.query([party_column(&Party::User)])?;
        let mut tickets = vec![];
        while let Some(row) = rows.next()? {
            let stored: Vec<u8> = row.get(0)?;
            let ticket: TicketSummary = rmp_serde::from_slice(&stored)?;
            if !ticket.is_for_user() {
                continue;
            }
            let Some(left) = room.checked_sub(stored.len()) else {
                break;
            };
            room = left;
            tickets.push(ticket);
        }
        Ok(tickets)
    }

    /// The `limit` closed tickets `party` owns that closed most recently.
    pub fn closed_tickets_of(&self, party: &Party, limit: usize) -> Result<Vec<TicketSummary>> {
        let mut stmt = self.db.prepare(
            "SELECT summary FROM tickets WHERE open=0 AND owner=?1 ORDER BY status_since DESC LIMIT ?2",
        )?;
        summaries(&mut stmt, params![party_column(party), limit])
    }

    /// Open tickets, in any project, that `agent` opened (TKT-061).
    pub fn open_tickets_requested_by(&self, agent: &str) -> Result<usize> {
        Ok(self.db.query_row(
            "SELECT COUNT(*) FROM ticket_requesters r JOIN tickets t ON t.id=r.ticket WHERE r.agent=?1 AND t.open=1",
            [agent],
            |row| row.get(0),
        )?)
    }

    /// The ticket whose work asked for `ticket`, if an agent opened it
    /// while working one (TKT-054).
    pub fn ticket_asking(&self, ticket: Id) -> Result<Option<Ticket>> {
        let payload: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT t.payload FROM ticket_asking a JOIN tickets t ON t.id=a.asking WHERE a.ticket=?1",
                [ticket.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(payload.map(|p| rmp_serde::from_slice(&p)).transpose()?)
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
        self.persist_tickets_publishing(vec![], writes, &[])
    }

    /// [`Store::persist_tickets`], also queuing news for the agents working
    /// other tickets, or these, after the writes.
    pub fn persist_tickets_waking(&mut self, writes: &[TicketWrite], queue: &[Wake]) -> Result<()> {
        self.persist_tickets_publishing(vec![], writes, queue)
    }

    /// [`Store::persist_tickets_waking`] for changes a trigger-sent run made:
    /// they carry `chain`, the firings behind that run (TRG-041), or, with
    /// none, fall back as any other write does.
    pub fn persist_tickets_chained(
        &mut self,
        writes: &[TicketWrite],
        queue: &[Wake],
        chain: Option<Vec<Id>>,
    ) -> Result<()> {
        let Some(chain) = chain else {
            return self.persist_tickets_waking(writes, queue);
        };
        let kinds = writes
            .iter()
            .map(|write| EventKind::ProjectChanged {
                id: write.ticket.project,
            })
            .collect();
        let fired = super::triggers::Fired {
            chain,
            ..Default::default()
        };
        self.persist_with(
            kinds,
            None,
            &Batch {
                writes,
                queue,
                fired: Some(&fired),
                ..Batch::default()
            },
        )
    }

    /// [`Store::persist_tickets_waking`], also publishing `first`, the
    /// events of snapshot changes saved in the same transaction.
    pub fn persist_tickets_publishing(
        &mut self,
        first: Vec<EventKind>,
        writes: &[TicketWrite],
        queue: &[Wake],
    ) -> Result<()> {
        let kinds = first
            .into_iter()
            .chain(
                writes
                    .iter()
                    // Tickets have no event of their own until clients show them;
                    // the project's notice tells clients its board changed.
                    .map(|write| EventKind::ProjectChanged {
                        id: write.ticket.project,
                    }),
            )
            .collect();
        self.persist_with(
            kinds,
            None,
            &Batch {
                writes,
                queue,
                ..Batch::default()
            },
        )
    }

    /// [`Store::persist`], also removing the news `sent` from the queue in
    /// the same transaction, so it is sent once.
    pub fn persist_sending(&mut self, kind: Option<EventKind>, sent: &[i64]) -> Result<()> {
        self.persist_with(
            kind.into_iter().collect(),
            None,
            &Batch {
                sent,
                ..Batch::default()
            },
        )
    }

    /// [`Store::persist_tickets_publishing`] for a review starting: `write`
    /// records the reviewer's conversation, and the review is noted as
    /// started for the history entry `sent` that asked for it.
    pub fn persist_review_start(
        &mut self,
        first: Vec<EventKind>,
        write: TicketWrite,
        sent: u64,
    ) -> Result<()> {
        let mut kinds = first;
        kinds.push(EventKind::ProjectChanged {
            id: write.ticket.project,
        });
        let review = [(write.ticket.id, sent)];
        self.persist_with(
            kinds,
            None,
            &Batch {
                writes: std::slice::from_ref(&write),
                reviews: &review,
                ..Batch::default()
            },
        )
    }

    /// The history entry that sent `ticket` for the review a run was last
    /// started for.
    pub fn review_started(&self, ticket: Id) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT sent FROM ticket_reviews WHERE ticket=?1",
                [ticket.to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The tickets with news queued, read from the oldest news of each.
    pub fn tickets_with_wakes(&self) -> Result<Vec<Id>> {
        let mut stmt = self.db.prepare(
            "SELECT payload FROM ticket_wakes \
             WHERE n IN (SELECT MIN(n) FROM ticket_wakes GROUP BY ticket) ORDER BY n",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        let mut tickets = vec![];
        for row in rows {
            let wake: Wake = rmp_serde::from_slice(&row?)?;
            tickets.push(wake.ticket);
        }
        Ok(tickets)
    }

    /// Up to `limit` of a ticket's queued news, oldest first.
    pub fn wakes_of(&self, ticket: Id, limit: u32) -> Result<Vec<(i64, Wake)>> {
        let mut stmt = self
            .db
            .prepare("SELECT n, payload FROM ticket_wakes WHERE ticket=?1 ORDER BY n LIMIT ?2")?;
        let rows = stmt.query_map(params![ticket.to_string(), limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut wakes = vec![];
        for row in rows {
            let (n, payload) = row?;
            wakes.push((n, rmp_serde::from_slice(&payload)?));
        }
        Ok(wakes)
    }

    /// Whether every one of `ns` is still queued.
    pub fn wakes_pending(&self, ns: &[i64]) -> Result<bool> {
        for n in ns {
            let found: Option<i64> = self
                .db
                .query_row("SELECT n FROM ticket_wakes WHERE n=?1", [n], |row| {
                    row.get(0)
                })
                .optional()?;
            if found.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Remove news no longer due: its ticket moved on.
    pub fn drop_wakes(&mut self, ns: &[i64]) -> Result<()> {
        let tx = self.db.transaction()?;
        for n in ns {
            tx.execute("DELETE FROM ticket_wakes WHERE n=?1", [n])?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn write(tx: &Transaction<'_>, batch: &Batch<'_>) -> Result<()> {
    for (ticket, sent) in batch.reviews {
        tx.execute(
            "INSERT INTO ticket_reviews(ticket, sent) VALUES(?1, ?2) ON CONFLICT(ticket) DO UPDATE SET sent=excluded.sent",
            params![ticket.to_string(), sent],
        )?;
    }
    for write in batch.writes {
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
        // A requester never changes: an agent's is recorded once, so the
        // open tickets it asked for are counted (TKT-061).
        if write.new
            && let Requester::Agent(agent) = &ticket.requester
        {
            tx.execute(
                "INSERT INTO ticket_requesters(ticket, agent) VALUES(?1, ?2)",
                params![id, agent],
            )?;
        }
        if write.new
            && let Some(asking) = write.asked_from
        {
            tx.execute(
                "INSERT INTO ticket_asking(ticket, asking) VALUES(?1, ?2)",
                params![id, asking.to_string()],
            )?;
        }
        // The manager that last handed it out follows it (AGT-094).
        if let Some(handed) = &write.handed_out {
            tx.execute(
                "INSERT INTO ticket_handed_out(ticket, agent, working) VALUES(?1, ?2, ?3) ON CONFLICT(ticket) DO UPDATE SET agent=excluded.agent, working=excluded.working",
                params![id, handed.agent, handed.working.to_string()],
            )?;
        }
        match write.closure {
            Some(closure) => {
                tx.execute(
                    "INSERT INTO ticket_closures(ticket, closure, leases_ended) VALUES(?1, ?2, 0) ON CONFLICT(ticket) DO UPDATE SET closure=excluded.closure, leases_ended=0",
                    params![id, closure.to_string()],
                )?;
            }
            None if ticket.status.is_open() => {
                tx.execute("DELETE FROM ticket_closures WHERE ticket=?1", [&id])?;
            }
            None => {}
        }
        for entry in &write.entries {
            // A primary key collision fails the transaction: history is
            // appended, never overwritten.
            tx.execute(
                "INSERT INTO ticket_history(ticket, seq, payload) VALUES(?1, ?2, ?3)",
                params![id, entry.seq, rmp_serde::to_vec_named(entry)?],
            )?;
        }
        // A new status ends the news queued for the ticket: if it is worked
        // again, its brief carries its history.
        if write
            .entries
            .iter()
            .any(|e| matches!(e.event, TicketEvent::Status { .. }))
        {
            tx.execute("DELETE FROM ticket_wakes WHERE ticket=?1", [&id])?;
        }
    }
    // Written after every ticket of the batch, so the ticket a manager
    // works is read as the batch leaves it.
    for write in batch.writes {
        if let Some(wake) = handed_out_news(tx, write)? {
            tx.execute(
                "INSERT INTO ticket_wakes(ticket, payload) VALUES(?1, ?2)",
                params![wake.ticket.to_string(), rmp_serde::to_vec_named(&wake)?],
            )?;
        }
    }
    for wake in batch.queue {
        tx.execute(
            "INSERT INTO ticket_wakes(ticket, payload) VALUES(?1, ?2)",
            params![wake.ticket.to_string(), rmp_serde::to_vec_named(wake)?],
        )?;
    }
    for n in batch.sent {
        tx.execute("DELETE FROM ticket_wakes WHERE n=?1", [n])?;
    }
    Ok(())
}

/// News for the manager that handed `write`'s ticket out, when the write
/// changes its status and someone else made the change (AGT-094): queued
/// on the ticket the manager worked when it handed it out, while the
/// manager still works that ticket. A close it already hears of as the
/// ticket's requester, parent or dependent (TKT-054, AGT-042) is not told
/// twice.
fn handed_out_news(tx: &Transaction<'_>, write: &TicketWrite) -> Result<Option<Wake>> {
    let ticket = &write.ticket;
    if !write
        .entries
        .iter()
        .any(|e| matches!(e.event, TicketEvent::Status { .. }))
    {
        return Ok(None);
    }
    let id = ticket.id.to_string();
    let row: Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT h.agent, t.payload FROM ticket_handed_out h JOIN tickets t ON t.id=h.working WHERE h.ticket=?1",
            [&id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((agent, working)) = row else {
        return Ok(None);
    };
    let working: Ticket = rmp_serde::from_slice(&working)?;
    let manager = Party::Agent(agent.clone());
    let Some(&conversation) = working.conversations.get(&agent) else {
        return Ok(None);
    };
    if working.id == ticket.id
        || working.status != TicketStatus::Active
        || working.assignee != manager
        || ticket.assignee == manager
    {
        return Ok(None);
    }
    let by_manager = Actor::Agent(agent.clone());
    let others = |e: &&TicketEntry| e.by != by_manager;
    if !write
        .entries
        .iter()
        .filter(others)
        .any(|e| matches!(e.event, TicketEvent::Status { .. }))
    {
        return Ok(None);
    }
    if !ticket.status.is_open() {
        let asked_from: Option<String> = tx
            .query_row(
                "SELECT asking FROM ticket_asking WHERE ticket=?1",
                [&id],
                |row| row.get(0),
            )
            .optional()?;
        if ticket.parent == Some(working.id)
            || working.depends_on.contains(&ticket.id)
            || (ticket.requester == Requester::Agent(agent.clone())
                && asked_from == Some(working.id.to_string()))
        {
            return Ok(None);
        }
    }
    let lines: Vec<String> = write
        .entries
        .iter()
        .filter(others)
        .filter(|e| {
            matches!(
                e.event,
                TicketEvent::Status { .. } | TicketEvent::Held { .. }
            )
        })
        .map(|e| {
            format!(
                "ticket {} \"{}\", which you handed out: {}",
                ticket.key,
                ticket.title,
                e.describe()
            )
        })
        .collect();
    Ok(Some(Wake {
        ticket: working.id,
        agent,
        conversation,
        text: lines.join("\n- "),
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use a206_core::tickets::{Requester, TicketKind, TicketPriority, TicketStatus};
    use std::collections::{BTreeMap, BTreeSet};

    pub(crate) fn ticket(assignee: &str, conversations: BTreeMap<String, Id>) -> Ticket {
        Ticket {
            id: Id::new_v4(),
            key: "B-1".into(),
            project: Id::new_v4(),
            kind: TicketKind::Task,
            title: "t".into(),
            brief: String::new(),
            acceptance: vec![],
            status: TicketStatus::Active,
            waiting: None,
            priority: TicketPriority::Normal,
            owner: Party::User,
            assignee: Party::Agent(assignee.into()),
            requester: Requester::User,
            parent: None,
            depends_on: BTreeSet::new(),
            links: vec![],
            conversations,
            opened_at: 1,
            status_since: 1,
            revision: 1,
            next_criterion: 1,
            last_held: None,
        }
    }

    /// A manager hears of the status of work it handed out only from
    /// others, while it works the ticket it handed it out from and the
    /// work is not back with it (AGT-094).
    #[test]
    fn a_manager_hears_of_work_it_handed_out_moved_by_others() {
        use a206_core::tickets::Actor;
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let conversation = Id::new_v4();
        let working = ticket("lead", [("lead".to_owned(), conversation)].into());
        let mut out = ticket("coder", BTreeMap::new());
        out.status = TicketStatus::Ready;
        let mut seq = 0;
        let mut write = |ticket: &Ticket, by: Option<Actor>, handed: bool| {
            seq += 1;
            TicketWrite {
                ticket: ticket.clone(),
                number: 1,
                new: seq == 1,
                entries: by
                    .into_iter()
                    .map(|by| TicketEntry {
                        seq,
                        at: 1,
                        by,
                        event: TicketEvent::Status {
                            from: TicketStatus::Ready,
                            to: ticket.status,
                            waiting: None,
                            reason: None,
                        },
                    })
                    .collect(),
                closure: None,
                asked_from: None,
                handed_out: handed.then(|| HandedOut {
                    agent: "lead".to_owned(),
                    working: working.id,
                }),
                failure: false,
            }
        };
        let mut lead_ticket = working.clone();
        lead_ticket.key = "B-2".into();
        store.persist_tickets(&[write(&out, None, true)]).unwrap();
        store
            .persist_tickets(&[TicketWrite {
                number: 2,
                new: true,
                ..write(&lead_ticket, None, false)
            }])
            .unwrap();
        let queued = |store: &Store| store.wakes_of(working.id, 64).unwrap().len();
        // Moved by the manager itself: nothing.
        out.status = TicketStatus::Waiting;
        store
            .persist_tickets(&[write(&out, Some(Actor::Agent("lead".into())), false)])
            .unwrap();
        assert_eq!(queued(&store), 0);
        // Moved by the user: the manager hears on the ticket it works.
        store
            .persist_tickets(&[write(&out, Some(Actor::User), false)])
            .unwrap();
        let wakes = store.wakes_of(working.id, 64).unwrap();
        assert_eq!(wakes.len(), 1);
        assert_eq!(wakes[0].1.conversation, conversation);
        assert!(
            wakes[0]
                .1
                .text
                .contains("which you handed out: the user moved it to Waiting")
        );
        // Back with the manager, the work is its own to act on.
        out.assignee = Party::Agent("lead".into());
        store
            .persist_tickets(&[write(&out, Some(Actor::User), false)])
            .unwrap();
        assert_eq!(queued(&store), 1);
        // Once the manager's ticket is no longer Active, nowhere to tell it.
        out.assignee = Party::Agent("coder".into());
        let mut paused = lead_ticket.clone();
        paused.status = TicketStatus::Waiting;
        store
            .persist_tickets(&[TicketWrite {
                number: 2,
                new: false,
                ..write(&paused, None, false)
            }])
            .unwrap();
        store
            .persist_tickets(&[write(&out, Some(Actor::Gateway), false)])
            .unwrap();
        assert_eq!(queued(&store), 1);
    }

    #[test]
    fn a_conversation_names_the_open_ticket_its_agent_holds_there() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let (worked, earlier, other) = (Id::new_v4(), Id::new_v4(), Id::new_v4());
        let held = ticket("coder", [("coder".to_owned(), worked)].into());
        // A ticket "coder" held before and handed on records its old
        // conversation, but is no longer its ticket.
        let handed_on = ticket(
            "reviewer",
            [
                ("coder".to_owned(), earlier),
                ("reviewer".to_owned(), other),
            ]
            .into(),
        );
        let write = |ticket: &Ticket, number| TicketWrite {
            ticket: ticket.clone(),
            number,
            new: true,
            entries: vec![],
            closure: None,
            asked_from: None,
            handed_out: None,
            failure: false,
        };
        store
            .persist_tickets(&[write(&held, 1), write(&handed_on, 2)])
            .unwrap();
        assert_eq!(
            store.open_ticket_worked_in("coder", worked).unwrap(),
            Some(held.id)
        );
        assert_eq!(store.open_ticket_worked_in("coder", earlier).unwrap(), None);
        assert_eq!(
            store.open_ticket_worked_in("reviewer", worked).unwrap(),
            None
        );
        assert_eq!(
            store.open_ticket_worked_in("reviewer", other).unwrap(),
            Some(handed_on.id)
        );
        // Once it closes, no conversation names it.
        let mut done = held.clone();
        done.status = TicketStatus::Done;
        store
            .persist_tickets(&[TicketWrite {
                new: false,
                ..write(&done, 1)
            }])
            .unwrap();
        assert_eq!(store.open_ticket_worked_in("coder", worked).unwrap(), None);
    }

    #[test]
    fn a_late_confirmation_does_not_vouch_for_a_later_closure() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let open = ticket("coder", BTreeMap::new());
        let id = open.id;
        let mut closed = open.clone();
        closed.status = TicketStatus::Cancelled;
        let write = |ticket: &Ticket, new, closure| TicketWrite {
            asked_from: None,
            handed_out: None,
            failure: false,
            ticket: ticket.clone(),
            number: 1,
            new,
            entries: vec![],
            closure,
        };
        let (first, second) = (Id::new_v4(), Id::new_v4());
        store.persist_tickets(&[write(&open, true, None)]).unwrap();
        assert!(!store.ticket_closure_confirmed(id).unwrap());
        store
            .persist_tickets(&[write(&closed, false, Some(first))])
            .unwrap();
        // Reopened and closed again before the first cleanup reported.
        store.persist_tickets(&[write(&open, false, None)]).unwrap();
        store
            .persist_tickets(&[write(&closed, false, Some(second))])
            .unwrap();
        store.confirm_ticket_closure(id, first).unwrap();
        assert!(!store.ticket_closure_confirmed(id).unwrap());
        store.confirm_ticket_closure(id, second).unwrap();
        assert!(store.ticket_closure_confirmed(id).unwrap());
        // A comment keeps the closure; reopening ends it with the write.
        store
            .persist_tickets(&[write(&closed, false, None)])
            .unwrap();
        assert!(store.ticket_closure_confirmed(id).unwrap());
        store.persist_tickets(&[write(&open, false, None)]).unwrap();
        assert!(!store.ticket_closure_confirmed(id).unwrap());
    }
}
