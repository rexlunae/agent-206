//! Gateways paired with this one (FED-001), one row each.
use super::tickets::Batch;
use super::{Result, Store};
use a206_core::EventKind;
use a206_core::peers::Peer;
use rusqlite::{OptionalExtension, Transaction, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS peers(name TEXT PRIMARY KEY, key TEXT NOT NULL UNIQUE, fingerprint TEXT NOT NULL, paired_at INTEGER NOT NULL);";

/// A pairing made or ended, written with the event that tells clients.
pub enum Change<'a> {
    Paired(&'a Peer),
    Unpaired(&'a str),
}

pub(super) fn write(tx: &Transaction<'_>, change: &Change<'_>) -> Result<()> {
    match change {
        Change::Paired(peer) => tx.execute(
            "INSERT INTO peers(name, key, fingerprint, paired_at) VALUES(?1, ?2, ?3, ?4)",
            params![
                peer.name,
                peer.key,
                peer.fingerprint,
                i64::try_from(peer.paired_at).unwrap_or(i64::MAX)
            ],
        )?,
        Change::Unpaired(name) => tx.execute("DELETE FROM peers WHERE name=?1", params![name])?,
    };
    Ok(())
}

impl Store {
    /// Every paired gateway, by name.
    pub fn peers(&self) -> Result<Vec<Peer>> {
        let mut query = self
            .db
            .prepare("SELECT name, key, fingerprint, paired_at FROM peers ORDER BY name")?;
        let rows = query.query_map([], |row| {
            Ok(Peer {
                name: row.get(0)?,
                key: row.get(1)?,
                fingerprint: row.get(2)?,
                paired_at: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The pairing named `name`, or the one holding `key`, if any.
    pub fn peer_named_or_holding(&self, name: &str, key: &str) -> Result<Option<Peer>> {
        Ok(self
            .db
            .query_row(
                "SELECT name, key, fingerprint, paired_at FROM peers WHERE name=?1 OR key=?2 LIMIT 1",
                params![name, key],
                |row| {
                    Ok(Peer {
                        name: row.get(0)?,
                        key: row.get(1)?,
                        fingerprint: row.get(2)?,
                        paired_at: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
                    })
                },
            )
            .optional()?)
    }

    /// Record `peer`; the caller has checked no pairing has its name or key.
    pub fn add_peer(&mut self, peer: &Peer) -> Result<()> {
        self.persist_pairing(Change::Paired(peer))
    }

    /// Remove the pairing named `name`; whether there was one.
    pub fn remove_peer(&mut self, name: &str) -> Result<bool> {
        let known = self.peers()?.iter().any(|peer| peer.name == name);
        if known {
            self.persist_pairing(Change::Unpaired(name))?;
        }
        Ok(known)
    }

    fn persist_pairing(&mut self, change: Change<'_>) -> Result<()> {
        let batch = Batch {
            pairing: Some(change),
            ..Batch::default()
        };
        self.persist_with(vec![EventKind::SettingsChanged], None, &batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Id;

    #[test]
    fn a_pairing_is_kept_only_with_the_event_that_tells_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let peer = |name: &str| Peer {
            name: name.to_owned(),
            key: Id::new_v4().to_string(),
            fingerprint: Id::new_v4().to_string(),
            paired_at: 1,
        };
        let (kept, refused) = (peer("lab"), peer("office"));
        store.add_peer(&kept).unwrap();
        store
            .db
            .execute_batch(
                "CREATE TRIGGER full BEFORE INSERT ON events
                 BEGIN SELECT RAISE(ABORT, 'no room'); END;",
            )
            .unwrap();
        assert!(store.add_peer(&refused).is_err());
        assert!(store.remove_peer(&kept.name).is_err());
        assert_eq!(store.peers().unwrap(), std::slice::from_ref(&kept));
        // Once there is room, the same change goes through.
        store.db.execute_batch("DROP TRIGGER full").unwrap();
        assert!(store.remove_peer(&kept.name).unwrap());
        assert!(!store.remove_peer(&kept.name).unwrap());
        assert_eq!(store.peers().unwrap(), []);
    }
}
