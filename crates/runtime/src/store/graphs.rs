//! Decision graphs and their runs (GRF-010, GRF-040), kept in the database
//! beside tickets and triggers. Graphs reach this table only through the
//! gateway's tools and commands, never from files, so nothing outside the
//! gateway can plant one.
use super::{Result, Store};
use a206_core::{
    EventKind,
    graphs::{Graph, GraphOutcome, GraphOwner, GraphRun, MAX_RUNS},
};
use rusqlite::{OptionalExtension, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS graphs(owner TEXT NOT NULL, name TEXT NOT NULL, payload BLOB NOT NULL, PRIMARY KEY(owner, name));
    CREATE TABLE IF NOT EXISTS graph_runs(seq INTEGER PRIMARY KEY AUTOINCREMENT, owner TEXT NOT NULL, name TEXT NOT NULL, run TEXT NOT NULL UNIQUE, payload BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS graph_runs_by_graph ON graph_runs(owner, name, seq);";

/// Settle the runs a restart interrupted: each ends cancelled, and its
/// graph counts it so.
pub(super) fn interrupted(db: &rusqlite::Connection) -> Result<()> {
    let mut stmt = db.prepare("SELECT owner, name, run, payload FROM graph_runs")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Vec<u8>>(3)?,
        ))
    })?;
    let mut settled = vec![];
    for row in rows {
        let (owner, name, id, payload) = row?;
        let mut run: GraphRun = rmp_serde::from_slice(&payload)?;
        if run.outcome == GraphOutcome::Running {
            run.outcome = GraphOutcome::Cancelled;
            settled.push((owner, name, id, run));
        }
    }
    drop(stmt);
    for (owner, name, id, run) in settled {
        db.execute(
            "UPDATE graph_runs SET payload=?1 WHERE run=?2",
            params![rmp_serde::to_vec_named(&run)?, id],
        )?;
        let payload: Option<Vec<u8>> = db
            .query_row(
                "SELECT payload FROM graphs WHERE owner=?1 AND name=?2",
                params![owner, name],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(payload) = payload {
            let mut graph: Graph = rmp_serde::from_slice(&payload)?;
            graph.counts.cancelled += 1;
            db.execute(
                "UPDATE graphs SET payload=?1 WHERE owner=?2 AND name=?3",
                params![rmp_serde::to_vec_named(&graph)?, owner, name],
            )?;
        }
    }
    Ok(())
}

impl Store {
    /// Every graph, or `owner`'s, by owner and name.
    pub fn graphs(&self, owner: Option<&GraphOwner>) -> Result<Vec<Graph>> {
        let mut found = vec![];
        let mut push = |payload: Vec<u8>| -> Result<()> {
            found.push(rmp_serde::from_slice::<Graph>(&payload)?);
            Ok(())
        };
        match owner {
            Some(owner) => {
                let mut stmt = self
                    .db
                    .prepare("SELECT payload FROM graphs WHERE owner=?1 ORDER BY name")?;
                for row in stmt.query_map([owner.key()], |row| row.get(0))? {
                    push(row?)?;
                }
            }
            None => {
                let mut stmt = self
                    .db
                    .prepare("SELECT payload FROM graphs ORDER BY owner, name")?;
                for row in stmt.query_map([], |row| row.get(0))? {
                    push(row?)?;
                }
            }
        }
        Ok(found)
    }

    pub fn graph(&self, owner: &GraphOwner, name: &str) -> Result<Option<Graph>> {
        let payload: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT payload FROM graphs WHERE owner=?1 AND name=?2",
                params![owner.key(), name],
                |row| row.get(0),
            )
            .optional()?;
        Ok(payload.map(|p| rmp_serde::from_slice(&p)).transpose()?)
    }

    pub fn graph_count(&self, owner: &GraphOwner) -> Result<usize> {
        let count: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM graphs WHERE owner=?1",
            [owner.key()],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// Save `graph`, replacing its owner's graph of that name, and publish it.
    pub fn put_graph(&mut self, graph: &Graph) -> Result<()> {
        self.db.execute(
            "INSERT INTO graphs(owner, name, payload) VALUES(?1, ?2, ?3)
             ON CONFLICT(owner, name) DO UPDATE SET payload=excluded.payload",
            params![
                graph.owner.key(),
                graph.draft.name,
                rmp_serde::to_vec_named(graph)?
            ],
        )?;
        self.persist(Some(EventKind::GraphChanged {
            owner: graph.owner.clone(),
            name: graph.draft.name.clone(),
        }))
    }

    /// Delete a graph and its runs; `false` when there was none.
    pub fn delete_graph(&mut self, owner: &GraphOwner, name: &str) -> Result<bool> {
        let tx = self.db.transaction()?;
        let gone = tx.execute(
            "DELETE FROM graphs WHERE owner=?1 AND name=?2",
            params![owner.key(), name],
        )?;
        tx.execute(
            "DELETE FROM graph_runs WHERE owner=?1 AND name=?2",
            params![owner.key(), name],
        )?;
        tx.commit()?;
        if gone == 0 {
            return Ok(false);
        }
        self.persist(Some(EventKind::GraphChanged {
            owner: owner.clone(),
            name: name.into(),
        }))?;
        Ok(true)
    }

    /// Delete every graph of `owner` and their runs without publishing,
    /// returning the names deleted, so a caller can publish them with its
    /// own change (an agent's deletion, GRF-010).
    pub fn delete_owner_graphs(&mut self, owner: &GraphOwner) -> Result<Vec<String>> {
        let tx = self.db.transaction()?;
        let names = {
            let mut stmt = tx.prepare("SELECT name FROM graphs WHERE owner=?1 ORDER BY name")?;
            stmt.query_map([owner.key()], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        tx.execute("DELETE FROM graphs WHERE owner=?1", [owner.key()])?;
        tx.execute("DELETE FROM graph_runs WHERE owner=?1", [owner.key()])?;
        tx.commit()?;
        Ok(names)
    }

    /// Record a run of `graph` as it is now, keeping the graph's newest
    /// [`MAX_RUNS`], and save `graph` (with its counts) in the same
    /// transaction.
    pub fn put_graph_run(&mut self, graph: &Graph, run: &GraphRun) -> Result<()> {
        let owner = graph.owner.key();
        let name = &graph.draft.name;
        let tx = self.db.transaction()?;
        let payload = rmp_serde::to_vec_named(run)?;
        let updated = tx.execute(
            "UPDATE graph_runs SET payload=?1 WHERE run=?2",
            params![payload, run.id.to_string()],
        )?;
        if updated == 0 {
            tx.execute(
                "INSERT INTO graph_runs(owner, name, run, payload) VALUES(?1, ?2, ?3, ?4)",
                params![owner, name, run.id.to_string(), payload],
            )?;
            tx.execute(
                "DELETE FROM graph_runs WHERE owner=?1 AND name=?2 AND seq NOT IN
                 (SELECT seq FROM graph_runs WHERE owner=?1 AND name=?2 ORDER BY seq DESC LIMIT ?3)",
                params![owner, name, MAX_RUNS],
            )?;
        }
        tx.execute(
            "UPDATE graphs SET payload=?1 WHERE owner=?2 AND name=?3",
            params![rmp_serde::to_vec_named(graph)?, owner, name],
        )?;
        tx.commit()?;
        self.persist(Some(EventKind::GraphChanged {
            owner: graph.owner.clone(),
            name: name.clone(),
        }))
    }

    /// A graph's latest runs, newest first.
    pub fn graph_runs(&self, owner: &GraphOwner, name: &str) -> Result<Vec<GraphRun>> {
        let mut stmt = self.db.prepare(
            "SELECT payload FROM graph_runs WHERE owner=?1 AND name=?2 ORDER BY seq DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![owner.key(), name, MAX_RUNS], |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        let mut found = vec![];
        for row in rows {
            found.push(rmp_serde::from_slice(&row?)?);
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::graphs::{GraphAuthor, GraphCounts, GraphDraft, Node};
    use std::collections::BTreeMap;

    fn graph(owner: GraphOwner, name: &str) -> Graph {
        Graph {
            id: a206_core::Id::new_v4(),
            owner,
            draft: GraphDraft {
                name: name.into(),
                description: String::new(),
                inputs: vec![],
                start: "done".into(),
                nodes: BTreeMap::from([(
                    "done".to_string(),
                    Node::Finish {
                        result: String::new(),
                    },
                )]),
            },
            revision: 1,
            enabled: true,
            author: GraphAuthor::User,
            saved_at: 0,
            counts: GraphCounts::default(),
        }
    }

    fn run(thread: a206_core::Id) -> GraphRun {
        GraphRun {
            id: a206_core::Id::new_v4(),
            thread,
            revision: 1,
            started_at: 0,
            ended_at: None,
            outcome: GraphOutcome::Running,
            path: vec![],
        }
    }

    #[test]
    fn graphs_are_kept_per_owner_and_deleting_one_removes_its_runs() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let coder = GraphOwner::Agent {
            agent: "coder".into(),
        };
        store.put_graph(&graph(coder.clone(), "build")).unwrap();
        store
            .put_graph(&graph(GraphOwner::Gateway, "build"))
            .unwrap();
        assert_eq!(store.graphs(Some(&coder)).unwrap().len(), 1);
        assert_eq!(store.graphs(None).unwrap().len(), 2);
        assert_eq!(store.graph_count(&GraphOwner::Gateway).unwrap(), 1);

        let saved = graph(coder.clone(), "build");
        store
            .put_graph_run(&saved, &run(a206_core::Id::new_v4()))
            .unwrap();
        assert_eq!(store.graph_runs(&coder, "build").unwrap().len(), 1);
        assert!(store.delete_graph(&coder, "build").unwrap());
        assert!(!store.delete_graph(&coder, "build").unwrap());
        assert!(store.graph_runs(&coder, "build").unwrap().is_empty());
        assert!(
            store
                .graph(&GraphOwner::Gateway, "build")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn deleting_an_owners_graphs_leaves_other_owners() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let coder = GraphOwner::Agent {
            agent: "coder".into(),
        };
        for name in ["build", "test"] {
            let saved = graph(coder.clone(), name);
            store.put_graph(&saved).unwrap();
            store
                .put_graph_run(&saved, &run(a206_core::Id::new_v4()))
                .unwrap();
        }
        store
            .put_graph(&graph(GraphOwner::Gateway, "build"))
            .unwrap();
        assert_eq!(
            store.delete_owner_graphs(&coder).unwrap(),
            vec!["build".to_string(), "test".to_string()]
        );
        assert!(store.graphs(Some(&coder)).unwrap().is_empty());
        assert!(store.graph_runs(&coder, "build").unwrap().is_empty());
        assert_eq!(store.graphs(None).unwrap().len(), 1);
    }

    #[test]
    fn only_the_newest_runs_are_kept_and_a_restart_cancels_running_ones() {
        let dir = tempfile::tempdir().unwrap();
        let owner = GraphOwner::Gateway;
        let thread = a206_core::Id::new_v4();
        let saved = graph(owner.clone(), "g");
        let last = {
            let mut store = Store::open(dir.path()).unwrap();
            store.put_graph(&saved).unwrap();
            let mut last = None;
            for _ in 0..MAX_RUNS + 3 {
                let mut next = run(thread);
                next.outcome = GraphOutcome::Cancelled;
                store.put_graph_run(&saved, &next).unwrap();
                last = Some(next);
            }
            assert_eq!(store.graph_runs(&owner, "g").unwrap().len(), MAX_RUNS);
            let running = run(thread);
            store.put_graph_run(&saved, &running).unwrap();
            let newest = store.graph_runs(&owner, "g").unwrap();
            assert_eq!(newest[0].id, running.id);
            assert_ne!(Some(newest[1].id), None);
            assert_eq!(newest[1].id, last.as_ref().map(|r| r.id).unwrap());
            running
        };
        let store = Store::open(dir.path()).unwrap();
        let runs = store.graph_runs(&owner, "g").unwrap();
        assert_eq!(runs[0].id, last.id);
        assert_eq!(runs[0].outcome, GraphOutcome::Cancelled);
        assert_eq!(
            store.graph(&owner, "g").unwrap().unwrap().counts.cancelled,
            1
        );
    }
}
