//! Sealed environments' records and keys in the main vault (ENV-010 –
//! ENV-016), and the store key inside an environment's own vault (ENV-013).
//!
//! Both live under reserved `__` keys, so no raw read or write, credential
//! request, import or export reaches them. An environment key is handed only
//! to a closure ([`Vault::with_environment_key`]), never returned, so it
//! leaves the broker only through the pipe the broker writes it to.
use crate::{Error, Secret, Vault};
use a206_vault_types::{
    DraftDefect, EnvironmentDraft, EnvironmentRecord, MAX_ENVIRONMENTS, environment_directory,
    same_name,
};
use ssh_key::rand_core::{OsRng, RngCore};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Every environment's record, as one JSON list.
const ENVIRONMENTS_KEY: &str = "__a206_environments";
/// In an environment's own vault: the key that seals its state (ENV-013).
const STORE_KEY: &str = "__a206_store_key";

fn key_key(id: Uuid) -> String {
    format!("__a206_environment_key:{id}")
}

/// 256 bits from the OS's secure random source, as 64 hex digits
/// (ENV-011). Hex, because the vault's password interface takes text.
fn random_key() -> Secret {
    let mut bytes = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *bytes);
    let mut hex = Zeroizing::new(String::with_capacity(64));
    for byte in bytes.iter() {
        for nibble in [byte >> 4, byte & 0xf] {
            hex.push(char::from(b"0123456789abcdef"[usize::from(nibble)]));
        }
    }
    Secret::new(std::mem::take(&mut *hex))
}

#[derive(Debug, thiserror::Error)]
pub enum EnvironmentError {
    #[error(transparent)]
    Draft(#[from] DraftDefect),
    #[error("another environment already has that name")]
    NameTaken,
    #[error("the vault already holds the most environments it may ({MAX_ENVIRONMENTS})")]
    TooMany,
    #[error("no such environment")]
    NotFound,
}

impl Vault {
    /// Every environment's record, oldest first (ENV-035).
    pub fn environments(&self) -> Result<Vec<EnvironmentRecord>, Error> {
        match self.raw(ENVIRONMENTS_KEY)? {
            None => Ok(Vec::new()),
            Some(json) => json
                .expose(|j| serde_json::from_str(j))
                .map_err(|_| Error::Corrupted),
        }
    }

    pub fn environment(&self, id: Uuid) -> Result<EnvironmentRecord, Error> {
        self.environments()?
            .into_iter()
            .find(|e| e.id == id)
            .ok_or(EnvironmentError::NotFound.into())
    }

    /// Record a new environment and make its key, in one write (ENV-011).
    pub fn create_environment(
        &mut self,
        draft: EnvironmentDraft,
        now: u64,
    ) -> Result<EnvironmentRecord, Error> {
        draft.check().map_err(EnvironmentError::from)?;
        let mut all = self.environments()?;
        if all.len() >= MAX_ENVIRONMENTS {
            return Err(EnvironmentError::TooMany.into());
        }
        if all.iter().any(|e| same_name(&e.draft.name, &draft.name)) {
            return Err(EnvironmentError::NameTaken.into());
        }
        let id = loop {
            let id = Uuid::new_v4();
            let directory = environment_directory(id);
            if !all.iter().any(|e| environment_directory(e.id) == directory) {
                break id;
            }
        };
        let record = EnvironmentRecord {
            id,
            draft,
            created: now,
        };
        all.push(record.clone());
        let json = records_json(&all)?;
        let key = random_key();
        key.expose(|key| {
            self.commit(|inner| {
                inner.set(ENVIRONMENTS_KEY, json.as_str());
                inner.set(key_key(record.id).as_str(), key);
            })
        })?;
        Ok(record)
    }

    /// Change an environment's name, look or lock period (ENV-032).
    pub fn update_environment(
        &mut self,
        id: Uuid,
        draft: EnvironmentDraft,
    ) -> Result<EnvironmentRecord, Error> {
        draft.check().map_err(EnvironmentError::from)?;
        let mut all = self.environments()?;
        if all
            .iter()
            .any(|e| e.id != id && same_name(&e.draft.name, &draft.name))
        {
            return Err(EnvironmentError::NameTaken.into());
        }
        let record = all
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or(EnvironmentError::NotFound)?;
        record.draft = draft;
        let record = record.clone();
        let json = records_json(&all)?;
        self.commit(|inner| inner.set(ENVIRONMENTS_KEY, json.as_str()))?;
        Ok(record)
    }

    /// Forget an environment and its key in one write, so what is left of
    /// its directory can never be opened again (ENV-016).
    pub fn remove_environment(&mut self, id: Uuid) -> Result<EnvironmentRecord, Error> {
        let mut all = self.environments()?;
        let at = all
            .iter()
            .position(|e| e.id == id)
            .ok_or(EnvironmentError::NotFound)?;
        let record = all.remove(at);
        let json = records_json(&all)?;
        self.commit(|inner| {
            if all.is_empty() {
                crate::forget(inner, ENVIRONMENTS_KEY);
            } else {
                inner.set(ENVIRONMENTS_KEY, json.as_str());
            }
            crate::forget(inner, &key_key(id));
        })?;
        Ok(record)
    }

    /// Lend an environment's key to `use_key`, which writes it to that
    /// environment's broker and nowhere else (ENV-012).
    pub fn with_environment_key<T>(
        &self,
        id: Uuid,
        use_key: impl FnOnce(&Secret) -> T,
    ) -> Result<T, Error> {
        self.environment(id)?;
        let key = self.raw(&key_key(id))?.ok_or(Error::Corrupted)?;
        Ok(use_key(&key))
    }

    /// In an environment's own vault: its store key, made on first use
    /// (ENV-011, ENV-013).
    pub fn store_key(&mut self) -> Result<Secret, Error> {
        if let Some(key) = self.raw(STORE_KEY)? {
            return Ok(key);
        }
        let key = random_key();
        key.expose(|value| self.commit(|inner| inner.set(STORE_KEY, value)))?;
        Ok(key)
    }
}

fn records_json(all: &[EnvironmentRecord]) -> Result<String, Error> {
    serde_json::to_string(all).map_err(|_| Error::Corrupted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::unlocked;

    fn draft(name: &str) -> EnvironmentDraft {
        EnvironmentDraft::new(name, "lock", "violet")
    }

    /// ENV-010, ENV-011, ENV-016: records and keys are stored, listed,
    /// renamed and forgotten; keys are random, distinct and unreachable
    /// through raw names.
    #[test]
    fn environments_keep_records_and_keys() {
        let (_dir, mut vault, password) = unlocked();
        let a = vault.create_environment(draft("Alpha"), 1).unwrap();
        let b = vault.create_environment(draft("Beta"), 2).unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(vault.environments().unwrap(), [a.clone(), b.clone()]);
        let key_a = vault
            .with_environment_key(a.id, |k| k.expose(str::to_owned))
            .unwrap();
        let key_b = vault
            .with_environment_key(b.id, |k| k.expose(str::to_owned))
            .unwrap();
        assert_eq!(key_a.len(), 64);
        assert!(key_a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(key_a, key_b);
        // Reserved: no raw path, no listing.
        assert!(vault.names().unwrap().is_empty());
        assert!(matches!(
            vault.with_secret(&key_key(a.id), str::to_owned),
            Err(Error::InvalidName)
        ));
        // Survives a lock and unlock.
        vault.lock();
        vault.unlock(&password).unwrap();
        assert_eq!(
            vault
                .with_environment_key(a.id, |k| k.expose(str::to_owned))
                .unwrap(),
            key_a
        );
        // Rename keeps the key; names stay unique.
        assert!(matches!(
            vault.update_environment(b.id, draft("alpha")),
            Err(Error::Environment(EnvironmentError::NameTaken))
        ));
        let renamed = vault.update_environment(b.id, draft("Gamma")).unwrap();
        assert_eq!(renamed.draft.name, "Gamma");
        assert_eq!(renamed.created, 2);
        // Removing forgets the key.
        vault.remove_environment(a.id).unwrap();
        assert!(matches!(
            vault.with_environment_key(a.id, |_| ()),
            Err(Error::Environment(EnvironmentError::NotFound))
        ));
        assert!(!vault.has_raw(&key_key(a.id)).unwrap());
        assert_eq!(vault.environments().unwrap(), [renamed]);
    }

    #[test]
    fn drafts_and_names_are_checked() {
        let (_dir, mut vault, _) = unlocked();
        vault.create_environment(draft("Alpha"), 1).unwrap();
        assert!(matches!(
            vault.create_environment(draft(" ALPHA"), 1),
            Err(Error::Environment(EnvironmentError::Draft(
                DraftDefect::Name
            )))
        ));
        assert!(matches!(
            vault.create_environment(draft("ALPHA"), 1),
            Err(Error::Environment(EnvironmentError::NameTaken))
        ));
        assert!(matches!(
            vault.update_environment(Uuid::new_v4(), draft("New")),
            Err(Error::Environment(EnvironmentError::NotFound))
        ));
    }

    #[test]
    fn a_locked_vault_reveals_nothing() {
        let (_dir, mut vault, _) = unlocked();
        let a = vault.create_environment(draft("Alpha"), 1).unwrap();
        vault.lock();
        assert!(matches!(vault.environments(), Err(Error::Locked)));
        assert!(matches!(
            vault.with_environment_key(a.id, |_| ()),
            Err(Error::Locked)
        ));
    }

    /// ENV-013: the store key is made once and kept.
    #[test]
    fn store_key_is_stable() {
        let (_dir, mut vault, password) = unlocked();
        let first = vault.store_key().unwrap().expose(str::to_owned);
        vault.lock();
        vault.unlock(&password).unwrap();
        assert_eq!(vault.store_key().unwrap().expose(str::to_owned), first);
        assert!(vault.names().unwrap().is_empty());
    }
}
