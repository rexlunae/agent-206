//! Gateways paired with this one (FED-001), one row each.
use super::{Result, Store};
use a206_core::peers::Peer;
use rusqlite::{OptionalExtension, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS peers(name TEXT PRIMARY KEY, key TEXT NOT NULL UNIQUE, fingerprint TEXT NOT NULL, paired_at INTEGER NOT NULL);";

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
    pub fn add_peer(&self, peer: &Peer) -> Result<()> {
        self.db.execute(
            "INSERT INTO peers(name, key, fingerprint, paired_at) VALUES(?1, ?2, ?3, ?4)",
            params![
                peer.name,
                peer.key,
                peer.fingerprint,
                i64::try_from(peer.paired_at).unwrap_or(i64::MAX)
            ],
        )?;
        Ok(())
    }

    /// Remove the pairing named `name`; whether there was one.
    pub fn remove_peer(&self, name: &str) -> Result<bool> {
        Ok(self
            .db
            .execute("DELETE FROM peers WHERE name=?1", params![name])?
            > 0)
    }
}
