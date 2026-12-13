//! Ticket watchers and their posts (TKT-080, TKT-081). A history entry a
//! watcher may want is queued in the transaction that writes it; the
//! gateway claims each watcher's post, recorded `Posting` before it is
//! sent, then records how the delivery went on the entry it reports.
use super::{Result, Store, tickets::TicketWrite};
use a206_core::{
    Id,
    schedule::Delivery,
    tickets::{Arrival, Party, Ticket, TicketEntry, TicketEvent, TicketStatus, WaitingOn},
    watchers::{WatchEvent, WatchScope, Watcher, WatcherPost},
};
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::BTreeSet;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS watchers(id TEXT PRIMARY KEY, payload BLOB NOT NULL, after INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS watch_queue(n INTEGER PRIMARY KEY AUTOINCREMENT, payload BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS watch_posts(ticket TEXT NOT NULL, seq INTEGER NOT NULL, watcher TEXT NOT NULL, payload BLOB NOT NULL, PRIMARY KEY(ticket, seq, watcher));";

/// A history entry some watcher may post about.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Watched {
    /// The ticket as the write left it.
    pub ticket: Ticket,
    pub seq: u64,
    pub events: BTreeSet<WatchEvent>,
    /// What the user is asked, when the write sent them the ticket with a
    /// note, else the comment the same write added: why it waits on the
    /// user or how its run failed. Kept whole, as the ticket holds it: the
    /// post redacts it before cutting it to
    /// [`MAX_QUOTE`](a206_core::watchers::MAX_QUOTE), so a cut never
    /// splits a credential into a shape redaction would miss.
    pub quote: Option<String>,
    /// The agent the same write took the ticket from, such as a reviewer
    /// whose review failed: its watchers hear of it too, though the
    /// ticket no longer names it.
    #[serde(default)]
    pub handed_from: Option<String>,
}

impl Watched {
    /// Whether `scope` covers this entry: the ticket as written, or for an
    /// agent's watchers, the agent the write took it from.
    pub fn covered_by(&self, scope: &WatchScope) -> bool {
        scope.covers(&self.ticket)
            || matches!(scope, WatchScope::Agent(agent) if self.handed_from.as_ref() == Some(agent))
    }
}

/// A watcher's post, claimed and recorded `Posting`, still to be sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Claimed {
    pub watched: Watched,
    pub watcher: Watcher,
    /// The watcher's events the entry was.
    pub events: BTreeSet<WatchEvent>,
}

/// Which watcher events `entry` is; `failure` when the write sends the
/// ticket to the user because a run working it failed.
pub fn watch_events(entry: &TicketEntry, failure: bool) -> BTreeSet<WatchEvent> {
    let TicketEvent::Status { to, waiting, .. } = &entry.event else {
        return BTreeSet::new();
    };
    match to {
        TicketStatus::Done | TicketStatus::Cancelled => [WatchEvent::Closed].into(),
        TicketStatus::Waiting if *waiting == Some(WaitingOn::User) => {
            let mut events = BTreeSet::from([WatchEvent::WaitingOnUser]);
            if failure {
                events.insert(WatchEvent::Failed);
            }
            events
        }
        TicketStatus::Review => [WatchEvent::ReviewRequested].into(),
        TicketStatus::Backlog
        | TicketStatus::Ready
        | TicketStatus::Active
        | TicketStatus::Waiting => BTreeSet::new(),
    }
}

/// Queue the entries `writes` add that a watcher may post about. Nothing
/// is queued while there are no watchers.
pub(super) fn queue_watched(tx: &Transaction<'_>, writes: &[TicketWrite]) -> Result<()> {
    let any: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM watchers)", [], |row| {
        row.get(0)
    })?;
    if !any {
        return Ok(());
    }
    for write in writes {
        let asked = write.entries.iter().find_map(|entry| match &entry.event {
            TicketEvent::Held {
                how: Arrival::AskedUser,
                note: Some(note),
                ..
            } => Some(note),
            _ => None,
        });
        let comment = write.entries.iter().find_map(|entry| match &entry.event {
            TicketEvent::Comment(text) => Some(text),
            _ => None,
        });
        let quote = asked.or(comment).cloned();
        let handed = write
            .entries
            .iter()
            .any(|entry| matches!(entry.event, TicketEvent::Held { .. }));
        let handed_from = write
            .ticket
            .last_held
            .as_ref()
            .filter(|_| handed)
            .and_then(|last| match &last.from {
                Some(Party::Agent(agent)) => Some(agent.clone()),
                _ => None,
            });
        for entry in &write.entries {
            let events = watch_events(entry, write.failure);
            if events.is_empty() {
                continue;
            }
            let watched = Watched {
                ticket: write.ticket.clone(),
                seq: entry.seq,
                events,
                quote: quote.clone(),
                handed_from: handed_from.clone(),
            };
            tx.execute(
                "INSERT INTO watch_queue(payload) VALUES(?1)",
                [rmp_serde::to_vec_named(&watched)?],
            )?;
        }
    }
    Ok(())
}

/// `text` cut to at most `max` bytes, on a character boundary.
pub(crate) fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Settle posts a restart interrupted: one still `Posting` ends
/// `Unrecorded` and is not sent again.
pub(super) fn unrecorded(db: &rusqlite::Connection) -> Result<()> {
    let rows = db
        .prepare("SELECT ticket, seq, watcher, payload FROM watch_posts")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Vec<u8>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (ticket, seq, watcher, payload) in rows {
        let mut post: WatcherPost = rmp_serde::from_slice(&payload)?;
        if post.delivery == Delivery::Posting {
            post.delivery = Delivery::Unrecorded;
            db.execute(
                "UPDATE watch_posts SET payload=?1 WHERE ticket=?2 AND seq=?3 AND watcher=?4",
                params![rmp_serde::to_vec_named(&post)?, ticket, seq, watcher],
            )?;
        }
    }
    Ok(())
}

impl Store {
    /// Every watcher, oldest first.
    pub fn watchers(&self) -> Result<Vec<Watcher>> {
        let mut found: Vec<Watcher> = vec![];
        let mut stmt = self.db.prepare("SELECT payload FROM watchers")?;
        for row in stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))? {
            found.push(rmp_serde::from_slice(&row?)?);
        }
        found.sort_by_key(|watcher| (watcher.created, watcher.id));
        Ok(found)
    }

    /// Save a new watcher. It posts only about entries written after it.
    pub fn add_watcher(&mut self, watcher: &Watcher) -> Result<()> {
        let tx = self.db.transaction()?;
        let after: i64 = tx
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name='watch_queue'",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        tx.execute(
            "INSERT INTO watchers(id, payload, after) VALUES(?1, ?2, ?3)",
            params![
                watcher.id.to_string(),
                rmp_serde::to_vec_named(watcher)?,
                after
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Remove a watcher; `false` when there was none. Its posts stay.
    pub fn remove_watcher(&mut self, id: Id) -> Result<bool> {
        Ok(self
            .db
            .execute("DELETE FROM watchers WHERE id=?1", [id.to_string()])?
            > 0)
    }

    /// Claim the posts the oldest `limit` queued entries call for, each
    /// recorded `Posting`, and take those entries off the queue. A watcher
    /// posts about an entry once, and only one written after it was added.
    pub fn claim_watched(&mut self, limit: u32) -> Result<Vec<Claimed>> {
        let tx = self.db.transaction()?;
        let queued = tx
            .prepare("SELECT n, payload FROM watch_queue ORDER BY n LIMIT ?1")?
            .query_map([limit], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let watchers = tx
            .prepare("SELECT payload, after FROM watchers")?
            .query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(|(payload, after)| Ok((rmp_serde::from_slice::<Watcher>(&payload)?, after)))
            .collect::<Result<Vec<_>>>()?;
        let mut claimed = vec![];
        for (n, payload) in queued {
            let watched: Watched = rmp_serde::from_slice(&payload)?;
            for (watcher, after) in &watchers {
                let events: BTreeSet<WatchEvent> = watcher
                    .events
                    .intersection(&watched.events)
                    .copied()
                    .collect();
                if n <= *after || events.is_empty() || !watched.covered_by(&watcher.scope) {
                    continue;
                }
                let post = WatcherPost {
                    seq: watched.seq,
                    watcher: watcher.id,
                    destination: watcher.destination.clone(),
                    events: events.clone(),
                    delivery: Delivery::Posting,
                };
                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO watch_posts(ticket, seq, watcher, payload) VALUES(?1, ?2, ?3, ?4)",
                    params![
                        watched.ticket.id.to_string(),
                        i64::try_from(watched.seq).unwrap_or(i64::MAX),
                        watcher.id.to_string(),
                        rmp_serde::to_vec_named(&post)?
                    ],
                )?;
                if inserted > 0 {
                    claimed.push(Claimed {
                        watched: watched.clone(),
                        watcher: watcher.clone(),
                        events,
                    });
                }
            }
            tx.execute("DELETE FROM watch_queue WHERE n=?1", [n])?;
        }
        tx.commit()?;
        Ok(claimed)
    }

    /// Record how `watcher`'s post about entry `seq` of `ticket` went. A
    /// post that is no longer recorded is left so.
    pub fn record_post(
        &mut self,
        ticket: Id,
        seq: u64,
        watcher: Id,
        delivery: Delivery,
    ) -> Result<()> {
        let seq = i64::try_from(seq).unwrap_or(i64::MAX);
        let (ticket, watcher) = (ticket.to_string(), watcher.to_string());
        let Some(payload) = self
            .db
            .query_row(
                "SELECT payload FROM watch_posts WHERE ticket=?1 AND seq=?2 AND watcher=?3",
                params![ticket, seq, watcher],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
        else {
            return Ok(());
        };
        let mut post: WatcherPost = rmp_serde::from_slice(&payload)?;
        post.delivery = delivery;
        self.db.execute(
            "UPDATE watch_posts SET payload=?1 WHERE ticket=?2 AND seq=?3 AND watcher=?4",
            params![rmp_serde::to_vec_named(&post)?, ticket, seq, watcher],
        )?;
        Ok(())
    }

    /// The posts about entries `from` to `to` of `ticket`, by entry.
    pub fn ticket_posts(&self, ticket: Id, from: u64, to: u64) -> Result<Vec<WatcherPost>> {
        let mut found: Vec<WatcherPost> = vec![];
        let mut stmt = self.db.prepare(
            "SELECT payload FROM watch_posts WHERE ticket=?1 AND seq BETWEEN ?2 AND ?3 ORDER BY seq, watcher",
        )?;
        let rows = stmt.query_map(
            params![
                ticket.to_string(),
                i64::try_from(from).unwrap_or(i64::MAX),
                i64::try_from(to).unwrap_or(i64::MAX)
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        for row in rows {
            found.push(rmp_serde::from_slice(&row?)?);
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::tickets::{Actor, Party};
    use a206_core::watchers::WatchScope;

    fn entry(seq: u64, event: TicketEvent) -> TicketEntry {
        TicketEntry {
            seq,
            at: 1,
            by: Actor::Gateway,
            event,
        }
    }

    fn status(to: TicketStatus, waiting: Option<WaitingOn>) -> TicketEvent {
        TicketEvent::Status {
            from: TicketStatus::Active,
            to,
            waiting,
            reason: None,
        }
    }

    fn watcher(scope: WatchScope, events: &[WatchEvent]) -> Watcher {
        Watcher {
            id: Id::new_v4(),
            scope,
            destination: "hook".into(),
            events: events.iter().copied().collect(),
            created: 1,
        }
    }

    #[test]
    fn only_closing_waiting_on_the_user_failing_or_review_are_watched() {
        let of = |to, waiting, failure| watch_events(&entry(1, status(to, waiting)), failure);
        assert_eq!(
            of(TicketStatus::Done, None, false),
            [WatchEvent::Closed].into()
        );
        assert_eq!(
            of(TicketStatus::Cancelled, None, false),
            [WatchEvent::Closed].into()
        );
        assert_eq!(
            of(TicketStatus::Waiting, Some(WaitingOn::User), false),
            [WatchEvent::WaitingOnUser].into()
        );
        assert_eq!(
            of(TicketStatus::Waiting, Some(WaitingOn::User), true),
            [WatchEvent::WaitingOnUser, WatchEvent::Failed].into()
        );
        let outside = Some(WaitingOn::Outside("a reply".into()));
        assert!(of(TicketStatus::Waiting, outside, true).is_empty());
        assert_eq!(
            of(TicketStatus::Review, None, false),
            [WatchEvent::ReviewRequested].into()
        );
        assert!(of(TicketStatus::Ready, None, false).is_empty());
        assert!(watch_events(&entry(1, TicketEvent::Comment("c".into())), true).is_empty());
    }

    #[test]
    fn a_watcher_claims_each_entry_it_covers_once_and_a_restart_leaves_it_unrecorded() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let ticket = super::super::tickets::tests::ticket("rae", Default::default());
        let write = |ticket: &Ticket, entries, failure| TicketWrite {
            ticket: ticket.clone(),
            number: 1,
            new: false,
            entries,
            closure: None,
            asked_from: None,
            handed_out: None,
            failure,
        };
        // Written while there are no watchers: never queued.
        let mut waiting = ticket.clone();
        waiting.status = TicketStatus::Waiting;
        waiting.waiting = Some(WaitingOn::User);
        let asked = status(TicketStatus::Waiting, Some(WaitingOn::User));
        store
            .persist_tickets(&[write(&waiting, vec![entry(1, asked.clone())], true)])
            .unwrap();
        let mine = watcher(
            WatchScope::Agent("rae".into()),
            &[WatchEvent::Failed, WatchEvent::Closed],
        );
        let theirs = watcher(WatchScope::Agent("lee".into()), &[WatchEvent::Failed]);
        store.add_watcher(&mine).unwrap();
        store.add_watcher(&theirs).unwrap();
        assert!(store.claim_watched(64).unwrap().is_empty());

        // A failed run's write: the failure and its comment, to the
        // watcher of the agent's tickets only.
        let report = "The run failed: no model".to_owned();
        store
            .persist_tickets(&[write(
                &waiting,
                vec![
                    entry(2, TicketEvent::Comment(report.clone())),
                    entry(3, asked),
                ],
                true,
            )])
            .unwrap();
        let claimed = store.claim_watched(64).unwrap();
        let [post] = claimed.as_slice() else {
            panic!("one post: {claimed:?}");
        };
        assert_eq!(post.watcher.id, mine.id);
        assert_eq!(post.watched.seq, 3);
        assert_eq!(post.events, [WatchEvent::Failed].into());
        assert_eq!(post.watched.quote.as_deref(), Some(report.as_str()));
        assert_eq!(post.watched.ticket.assignee, Party::Agent("rae".into()));
        assert!(store.claim_watched(64).unwrap().is_empty());
        let posted = store.ticket_posts(ticket.id, 1, 3).unwrap();
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].delivery, Delivery::Posting);

        // Cut short by a stop, the post ends Unrecorded and is not claimed
        // again.
        drop(store);
        let mut store = Store::open(directory.path()).unwrap();
        let posted = store.ticket_posts(ticket.id, 1, 3).unwrap();
        assert_eq!(posted[0].delivery, Delivery::Unrecorded);
        assert!(store.claim_watched(64).unwrap().is_empty());
        store
            .record_post(ticket.id, 3, mine.id, Delivery::Sent { parts: 1 })
            .unwrap();
        assert_eq!(
            store.ticket_posts(ticket.id, 3, 3).unwrap()[0].delivery,
            Delivery::Sent { parts: 1 }
        );
        assert!(store.ticket_posts(ticket.id, 1, 2).unwrap().is_empty());
        assert!(store.remove_watcher(mine.id).unwrap());
        assert!(!store.remove_watcher(mine.id).unwrap());
        assert_eq!(store.watchers().unwrap(), vec![theirs]);
    }

    #[test]
    fn the_agent_a_write_took_the_ticket_from_hears_of_it_with_the_question() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let reviewer = watcher(WatchScope::Agent("lee".into()), &[WatchEvent::Failed]);
        store.add_watcher(&reviewer).unwrap();
        // The owner's ticket, taken from its reviewer: failed, with a
        // question for the user beside the gateway's comment.
        let mut ticket = super::super::tickets::tests::ticket("rae", Default::default());
        ticket.status = TicketStatus::Waiting;
        ticket.waiting = Some(WaitingOn::User);
        ticket.assignee = Party::User;
        ticket.last_held = Some(a206_core::tickets::LastHeld {
            from: Some(Party::Agent("lee".into())),
            to: Party::User,
            how: Arrival::AskedUser,
            at: 1,
        });
        let question = "Which branch holds the fix?".to_owned();
        let entries = vec![
            entry(1, TicketEvent::Comment("The review failed".into())),
            entry(2, status(TicketStatus::Waiting, Some(WaitingOn::User))),
            entry(
                3,
                TicketEvent::Held {
                    to: Party::User,
                    how: Arrival::AskedUser,
                    note: Some(question.clone()),
                },
            ),
        ];
        let write = TicketWrite {
            ticket,
            number: 1,
            new: false,
            entries,
            closure: None,
            asked_from: None,
            handed_out: None,
            failure: true,
        };
        store.persist_tickets(&[write]).unwrap();
        let claimed = store.claim_watched(64).unwrap();
        let [post] = claimed.as_slice() else {
            panic!("one post: {claimed:?}");
        };
        assert_eq!(post.watcher.id, reviewer.id);
        assert_eq!(post.watched.handed_from.as_deref(), Some("lee"));
        assert_eq!(post.watched.quote.as_deref(), Some(question.as_str()));
    }
}
