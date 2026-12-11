//! Tickets and their history, kept in the database rather than the snapshot
//! so a project can hold thousands and clients read them in pages (TKT-092).
use super::{Result, Store};
use a206_core::{
    EventKind, Id,
    tickets::{Party, Requester, Ticket, TicketEntry, TicketEvent, TicketSummary},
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
    CREATE TABLE IF NOT EXISTS ticket_asking(ticket TEXT PRIMARY KEY, asking TEXT NOT NULL);";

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
    /// The write sends the ticket to the user because a run working it
    /// failed, for watchers of failures (TKT-080).
    pub failure: bool,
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

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use a206_core::tickets::{Requester, TicketKind, TicketPriority, TicketStatus};
    use std::collections::{BTreeMap, BTreeSet};

    pub(in crate::store) fn ticket(assignee: &str, conversations: BTreeMap<String, Id>) -> Ticket {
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
