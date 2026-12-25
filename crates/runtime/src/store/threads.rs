//! SQLite-indexed lightweight thread metadata, tag index and cursor-paginated
//! listing (GW-008, GW-009).
use super::{Result, Store, StoreError};
use a206_core::{
    DEFAULT_THREAD_LIST_LIMIT, Id, MAX_THREAD_LIST_LIMIT, Thread, ThreadListFilter, ThreadPage,
    ThreadSummary,
};
use rusqlite::{Transaction, params, params_from_iter, types::Value};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum encoded bytes of replayed events returned inside one
/// `Reply::Subscribed` frame, leaving headroom for the frame envelope under
/// [`a206_protocol::MAX_FRAME`]. Replays exceeding this return
/// [`ReplayResult::ResyncRequired`] so the subscriber never disconnects.
pub const MAX_SUBSCRIBE_REPLAY_BYTES: usize = a206_protocol::MAX_FRAME - 64 * 1024;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS thread_index(
        id TEXT PRIMARY KEY,
        project_id TEXT,
        archived INTEGER NOT NULL DEFAULT 0,
        starred INTEGER NOT NULL DEFAULT 0,
        group_id TEXT,
        sort_key INTEGER NOT NULL DEFAULT 0,
        summary BLOB NOT NULL
    );
    CREATE INDEX IF NOT EXISTS thread_index_order
        ON thread_index(sort_key DESC, id DESC);
    CREATE INDEX IF NOT EXISTS thread_index_project
        ON thread_index(project_id, sort_key DESC, id DESC);
    CREATE INDEX IF NOT EXISTS thread_index_archived
        ON thread_index(archived, sort_key DESC, id DESC);
    CREATE INDEX IF NOT EXISTS thread_index_starred
        ON thread_index(starred, sort_key DESC, id DESC);
    CREATE INDEX IF NOT EXISTS thread_index_group
        ON thread_index(group_id, sort_key DESC, id DESC);
    CREATE TABLE IF NOT EXISTS thread_tags(
        thread_id TEXT NOT NULL,
        tag TEXT NOT NULL,
        PRIMARY KEY(thread_id, tag)
    );
    CREATE INDEX IF NOT EXISTS thread_tags_by_tag
        ON thread_tags(tag, thread_id);";

/// Rebuild `thread_index` and `thread_tags` from the authoritative snapshot on
/// store startup, returning the cached encoded summary bytes per thread.
pub(super) fn rebuild(tx: &Transaction<'_>, threads: &[Thread]) -> Result<BTreeMap<Id, Vec<u8>>> {
    tx.execute("DELETE FROM thread_tags", [])?;
    tx.execute("DELETE FROM thread_index", [])?;
    let mut cache = BTreeMap::new();
    for thread in threads {
        let summary = ThreadSummary::from_thread(thread);
        let bytes = rmp_serde::to_vec_named(&summary)?;
        upsert_row(tx, &summary, &bytes)?;
        cache.insert(thread.id, bytes);
    }
    Ok(cache)
}

/// Incrementally synchronize `thread_index` and `thread_tags` inside the same
/// transaction as `snapshot` so only changed or removed threads touch SQLite.
pub(super) fn sync(
    tx: &Transaction<'_>,
    threads: &[Thread],
    previous: &BTreeMap<Id, Vec<u8>>,
) -> Result<BTreeMap<Id, Vec<u8>>> {
    let mut next = BTreeMap::new();
    let mut current_ids = BTreeSet::new();
    for thread in threads {
        current_ids.insert(thread.id);
        let summary = ThreadSummary::from_thread(thread);
        let bytes = rmp_serde::to_vec_named(&summary)?;
        if previous.get(&thread.id).is_none_or(|old| old != &bytes) {
            upsert_row(tx, &summary, &bytes)?;
        }
        next.insert(thread.id, bytes);
    }
    for removed in previous.keys().filter(|id| !current_ids.contains(id)) {
        let id_str = removed.to_string();
        tx.execute("DELETE FROM thread_tags WHERE thread_id=?1", [&id_str])?;
        tx.execute("DELETE FROM thread_index WHERE id=?1", [&id_str])?;
    }
    Ok(next)
}

fn upsert_row(tx: &Transaction<'_>, summary: &ThreadSummary, bytes: &[u8]) -> Result<()> {
    let id_str = summary.id.to_string();
    let project_str = summary.project.map(|p| p.to_string());
    let sort_key = i64::try_from(summary.updated_at).unwrap_or(i64::MAX);
    tx.execute(
        "INSERT INTO thread_index(id, project_id, archived, starred, group_id, sort_key, summary)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            archived = excluded.archived,
            starred = excluded.starred,
            group_id = excluded.group_id,
            sort_key = excluded.sort_key,
            summary = excluded.summary",
        params![
            &id_str,
            project_str,
            i64::from(summary.annotations.archived),
            i64::from(summary.annotations.starred),
            summary.annotations.group_id.as_deref(),
            sort_key,
            bytes,
        ],
    )?;
    tx.execute("DELETE FROM thread_tags WHERE thread_id=?1", [&id_str])?;
    for tag in &summary.annotations.tags {
        tx.execute(
            "INSERT OR IGNORE INTO thread_tags(thread_id, tag) VALUES(?1, ?2)",
            params![&id_str, tag],
        )?;
    }
    Ok(())
}

/// Encode a deterministic keyset cursor for `(sort_key DESC, id DESC)`.
pub(crate) fn encode_cursor(sort_key: u64, id: Id) -> String {
    format!("v1:{sort_key}:{id}")
}

/// Strictly validate and decode a keyset cursor.
pub(crate) fn decode_cursor(raw: &str) -> Result<(i64, String)> {
    if raw.is_empty() || raw.len() > 128 {
        return Err(StoreError::InvalidCursor);
    }
    let rest = raw.strip_prefix("v1:").ok_or(StoreError::InvalidCursor)?;
    let (ts_str, id_str) = rest.split_once(':').ok_or(StoreError::InvalidCursor)?;
    if id_str.contains(':') {
        return Err(StoreError::InvalidCursor);
    }
    let ts: u64 = ts_str.parse().map_err(|_| StoreError::InvalidCursor)?;
    if ts.to_string() != ts_str {
        return Err(StoreError::InvalidCursor);
    }
    let sort_key = i64::try_from(ts).map_err(|_| StoreError::InvalidCursor)?;
    let parsed_id = Id::parse_str(id_str).map_err(|_| StoreError::InvalidCursor)?;
    if parsed_id.to_string() != id_str {
        return Err(StoreError::InvalidCursor);
    }
    Ok((sort_key, parsed_id.to_string()))
}

/// Result of checking a client's event cursor against the durable journal.
#[derive(Debug)]
pub enum ReplayResult {
    /// Catch-up events strictly after `since`, in ascending sequence order.
    Replay {
        last_event: u64,
        events: Vec<a206_core::Event>,
    },
    /// `since` is ahead of `last_event` or older than the earliest retained
    /// journal entry; the client must fetch a fresh snapshot and resubscribe.
    ResyncRequired {
        last_event: u64,
        earliest_available: u64,
    },
}

impl Store {
    /// Cursor-paginated lightweight listing of threads backed by the SQLite
    /// `thread_index` and `thread_tags` tables (GW-008, GW-009).
    pub fn list_threads(
        &self,
        cursor: Option<&str>,
        limit: u32,
        filter: &ThreadListFilter,
    ) -> Result<ThreadPage> {
        let effective_limit = if limit == 0 {
            DEFAULT_THREAD_LIST_LIMIT
        } else {
            limit.min(MAX_THREAD_LIST_LIMIT)
        };
        let decoded_cursor = cursor.map(decode_cursor).transpose()?;

        let mut base_clauses: Vec<String> = Vec::new();
        let mut base_params: Vec<Value> = Vec::new();

        if let Some(archived) = filter.archived {
            base_clauses.push("t.archived = ?".to_owned());
            base_params.push(Value::Integer(i64::from(archived)));
        }
        if let Some(starred) = filter.starred {
            base_clauses.push("t.starred = ?".to_owned());
            base_params.push(Value::Integer(i64::from(starred)));
        }
        if let Some(group_id) = &filter.group_id {
            base_clauses.push("t.group_id = ?".to_owned());
            base_params.push(Value::Text(group_id.clone()));
        }
        if let Some(project_id) = filter.project_id {
            base_clauses.push("t.project_id = ?".to_owned());
            base_params.push(Value::Text(project_id.to_string()));
        }
        if let Some(tag) = &filter.tag {
            base_clauses.push(
                "EXISTS (SELECT 1 FROM thread_tags tt WHERE tt.thread_id = t.id AND tt.tag = ?)"
                    .to_owned(),
            );
            base_params.push(Value::Text(tag.clone()));
        }

        let base_where = if base_clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", base_clauses.join(" AND "))
        };

        let count_sql = format!("SELECT COUNT(*) FROM thread_index t{base_where}");
        let total_i64: i64 =
            self.db
                .query_row(&count_sql, params_from_iter(base_params.iter()), |row| {
                    row.get(0)
                })?;
        let total = usize::try_from(total_i64).unwrap_or(0);

        let mut page_clauses = base_clauses;
        let mut page_params = base_params;
        if let Some((cursor_ts, cursor_id)) = decoded_cursor {
            page_clauses.push("(t.sort_key < ? OR (t.sort_key = ? AND t.id < ?))".to_owned());
            page_params.push(Value::Integer(cursor_ts));
            page_params.push(Value::Integer(cursor_ts));
            page_params.push(Value::Text(cursor_id));
        }

        let page_where = if page_clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", page_clauses.join(" AND "))
        };
        let fetch_limit = i64::from(effective_limit) + 1;
        page_params.push(Value::Integer(fetch_limit));

        let page_sql = format!(
            "SELECT t.summary FROM thread_index t{page_where} ORDER BY t.sort_key DESC, t.id DESC LIMIT ?"
        );
        let mut stmt = self.db.prepare(&page_sql)?;
        let rows = stmt.query_map(params_from_iter(page_params.iter()), |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        let mut items: Vec<ThreadSummary> = rows
            .map(|row| Ok(rmp_serde::from_slice(&row?)?))
            .collect::<Result<_>>()?;

        let has_more = items.len() > effective_limit as usize;
        if has_more {
            items.truncate(effective_limit as usize);
        }
        let next_cursor = if has_more {
            items
                .last()
                .map(|last| encode_cursor(last.updated_at, last.id))
        } else {
            None
        };

        Ok(ThreadPage {
            items,
            next_cursor,
            total,
        })
    }

    /// Read replay catch-up events for [`a206_core::Command::Subscribe`] (GW-008),
    /// or return [`ReplayResult::ResyncRequired`] when `since` is outside the
    /// retained journal window.
    pub fn events_for_subscribe(&self, since: u64) -> Result<ReplayResult> {
        let last_event = self.state.last_event;
        let earliest: Option<u64> = self
            .db
            .query_row("SELECT MIN(seq) FROM events", [], |row| {
                row.get::<_, Option<i64>>(0)
            })?
            .map(|v| u64::try_from(v).unwrap_or(0));

        if since > last_event {
            return Ok(ReplayResult::ResyncRequired {
                last_event,
                earliest_available: earliest.unwrap_or(last_event),
            });
        }
        if since == last_event {
            return Ok(ReplayResult::Replay {
                last_event,
                events: Vec::new(),
            });
        }
        let gap = earliest.is_none_or(|min_seq| min_seq > since.saturating_add(1))
            || last_event.saturating_sub(since) > 10_000;
        if gap {
            return Ok(ReplayResult::ResyncRequired {
                last_event,
                earliest_available: earliest.unwrap_or(last_event),
            });
        }

        let mut stmt = self
            .db
            .prepare("SELECT payload FROM events WHERE seq > ?1 ORDER BY seq")?;
        let rows = stmt.query_map([since], |row| row.get::<_, Vec<u8>>(0))?;
        let mut events = Vec::new();
        let mut encoded_bytes = 0usize;
        for row in rows {
            let payload = row?;
            encoded_bytes = encoded_bytes.saturating_add(payload.len());
            if encoded_bytes > MAX_SUBSCRIBE_REPLAY_BYTES {
                return Ok(ReplayResult::ResyncRequired {
                    last_event,
                    earliest_available: earliest.unwrap_or(last_event),
                });
            }
            events.push(rmp_serde::from_slice(&payload)?);
        }
        Ok(ReplayResult::Replay { last_event, events })
    }

    /// Prune journal entries strictly below `min_seq` (test helper for
    /// deterministic replay-gap testing without inserting 10,000 events).
    #[cfg(test)]
    pub(crate) fn prune_events_before_for_test(&self, min_seq: u64) -> Result<()> {
        self.db
            .execute("DELETE FROM events WHERE seq < ?1", [min_seq])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{CodingBackend, EventKind, Message, Mode, Role, ThreadAnnotations};

    #[test]
    fn cursor_decoding_rejects_malformed_inputs() {
        let id = Id::new_v4();
        let valid = encode_cursor(42, id);
        assert_eq!(decode_cursor(&valid).unwrap(), (42, id.to_string()));

        for bad in [
            "",
            "v2:42:00000000-0000-0000-0000-000000000000",
            "v1:+42:00000000-0000-0000-0000-000000000000",
            "v1:042:00000000-0000-0000-0000-000000000000",
            "v1:abc:00000000-0000-0000-0000-000000000000",
            "v1:42:not-a-uuid",
            "v1:42:00000000-0000-0000-0000-000000000000:extra",
            &format!("v1:42:{}", id.to_string().to_uppercase()),
        ] {
            assert!(
                matches!(decode_cursor(bad), Err(StoreError::InvalidCursor)),
                "expected InvalidCursor for {bad:?}"
            );
        }
    }

    #[test]
    fn sqlite_thread_index_paginates_and_filters_deterministically() {
        // GW-008, GW-009: cursor pagination, deterministic ordering, filtering,
        // lightweight summary without message payloads.
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let proj_a = Id::new_v4();
        let proj_b = Id::new_v4();

        for i in 0..5u64 {
            let mut t = Thread::new(format!("Thread {i}"), Mode::Chat);
            t.created_at = 100 + i;
            t.updated_at = 100 + (i / 2); // deliberate timestamp ties to exercise id tiebreaker
            t.project = Some(if i % 2 == 0 { proj_a } else { proj_b });
            t.annotations = ThreadAnnotations {
                archived: i == 0,
                starred: i >= 3,
                tags: if i % 2 == 0 {
                    vec!["ops".into(), "shared".into()]
                } else {
                    vec!["shared".into()]
                },
                group_id: (i >= 2).then(|| "group-1".into()),
            };
            t.messages.push(Message::new(
                Role::User,
                "payload not in summary".into(),
                100 + (i / 2),
                CodingBackend::Native,
            ));
            store.state.threads.push(t);
        }
        store.persist(None).unwrap();

        // Walk all 5 threads 2 at a time and ensure strict (sort_key DESC, id DESC) order.
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = store
                .list_threads(cursor.as_deref(), 2, &ThreadListFilter::default())
                .unwrap();
            assert_eq!(page.total, 5);
            seen.extend(page.items);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(seen.len(), 5);
        for pair in seen.windows(2) {
            let a = (pair[0].updated_at, pair[0].id.to_string());
            let b = (pair[1].updated_at, pair[1].id.to_string());
            assert!(a > b, "expected strict descending order: {a:?} > {b:?}");
            assert_eq!(pair[0].message_count, 1);
        }

        // Combined filter: project A, non-archived, tag "ops", group "group-1".
        let filtered = store
            .list_threads(
                None,
                50,
                &ThreadListFilter {
                    archived: Some(false),
                    starred: Some(true),
                    tag: Some("ops".into()),
                    group_id: Some("group-1".into()),
                    project_id: Some(proj_a),
                },
            )
            .unwrap();
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.items[0].title, "Thread 4");
        assert!(filtered.next_cursor.is_none());
    }

    #[test]
    fn subscribe_replay_detects_pruned_gap_and_future_cursor() {
        // GW-008: replay catch-up and ResyncRequired on gap or future cursor.
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let id = Id::new_v4();
        for _ in 0..5 {
            store
                .persist(Some(EventKind::ThreadChanged { id }))
                .unwrap();
        }
        assert_eq!(store.state.last_event, 5);

        // Normal replay from 2 yields sequences 3, 4, 5.
        match store.events_for_subscribe(2).unwrap() {
            ReplayResult::Replay { last_event, events } => {
                assert_eq!(last_event, 5);
                let seqs: Vec<u64> = events.iter().map(|e| e.sequence).collect();
                assert_eq!(seqs, vec![3, 4, 5]);
            }
            ReplayResult::ResyncRequired { .. } => panic!("expected replay"),
        }

        // Future cursor triggers ResyncRequired.
        assert!(matches!(
            store.events_for_subscribe(99).unwrap(),
            ReplayResult::ResyncRequired {
                last_event: 5,
                earliest_available: 1
            }
        ));

        // Pruned events below 4 make cursor 1 unreplayable.
        store.prune_events_before_for_test(4).unwrap();
        assert!(matches!(
            store.events_for_subscribe(1).unwrap(),
            ReplayResult::ResyncRequired {
                last_event: 5,
                earliest_available: 4
            }
        ));
        // Cursor 3 (next event is 4, which IS retained) still replays cleanly.
        match store.events_for_subscribe(3).unwrap() {
            ReplayResult::Replay { last_event, events } => {
                assert_eq!(last_event, 5);
                let seqs: Vec<u64> = events.iter().map(|e| e.sequence).collect();
                assert_eq!(seqs, vec![4, 5]);
            }
            ReplayResult::ResyncRequired { .. } => panic!("expected replay from 3"),
        }
    }

    #[test]
    fn subscribe_replay_returns_resync_when_encoded_bytes_exceed_frame_budget() {
        // Retained cursor whose replay fits within the 10,000-event window but
        // exceeds the framed MessagePack byte budget must return ResyncRequired
        // rather than producing an unencodable Subscribed reply.
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let huge_download = a206_core::Download {
            id: Id::new_v4(),
            name: "model.gguf".into(),
            source: "x".repeat(64 * 1024),
            received: 0,
            total: Some(1),
            state: a206_core::DownloadState::Running,
            error: None,
            sha256: None,
            failure: None,
            joshua_instance: None,
            group: None,
            resumable: false,
            transport: a206_core::DownloadTransport::Http,
            peers: None,
        };
        // Persist 80 events of ~64 KiB each (~5.1 MiB > 4 MiB MAX_FRAME).
        store
            .persist_all(vec![EventKind::DownloadChanged(huge_download); 80])
            .unwrap();
        assert_eq!(store.state.last_event, 80);

        // Replaying from 0 exceeds MAX_SUBSCRIBE_REPLAY_BYTES -> ResyncRequired.
        assert!(matches!(
            store.events_for_subscribe(0).unwrap(),
            ReplayResult::ResyncRequired {
                last_event: 80,
                earliest_available: 1,
            }
        ));

        // Replaying just the last event (~64 KiB) still fits cleanly.
        match store.events_for_subscribe(79).unwrap() {
            ReplayResult::Replay { last_event, events } => {
                assert_eq!(last_event, 80);
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].sequence, 80);
            }
            ReplayResult::ResyncRequired { .. } => panic!("small replay should succeed"),
        }
    }
}
