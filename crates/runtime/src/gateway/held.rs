//! Credential-shaped values removed from a run's tool results, held in
//! memory for that run so an agent may store one by its handle without the
//! value entering model context (AUTH-099). Nothing here is written to
//! disk, logged or sent to a client, and a run's values go when it ends.
use super::{Result, poisoned};
use a206_core::Id;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

/// The most values one run holds; later ones are removed as before, with
/// no handle.
pub const MAX_HELD: usize = 32;

struct Held {
    handle: String,
    value: Zeroizing<String>,
}

/// Values held per conversation, for its current run.
#[derive(Clone, Default)]
pub struct HeldValues(Arc<Mutex<BTreeMap<Id, Vec<Held>>>>);

impl HeldValues {
    /// Hold `value`, removed from a tool result of `thread`'s run, and name
    /// it by a new handle; `None` when the run holds all it may or the
    /// value is too long to store. The same value seen again keeps its
    /// handle.
    pub fn hold(&self, thread: Id, value: &str) -> Option<String> {
        if value.is_empty() || value.len() > a206_vault::MAX_STORED_VALUE {
            return None;
        }
        let mut held = self.0.lock().ok()?;
        let run = held.entry(thread).or_default();
        if let Some(seen) = run.iter().find(|h| *h.value == value) {
            return Some(seen.handle.clone());
        }
        if run.len() >= MAX_HELD {
            return None;
        }
        // Random, so one run's handle names nothing in another, and not
        // credential-shaped, so the marker itself is never removed.
        let handle = format!("held-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        run.push(Held {
            handle: handle.clone(),
            value: Zeroizing::new(value.to_owned()),
        });
        Some(handle)
    }

    /// The value `handle` names in `thread`'s run, if it holds one.
    pub fn get(&self, thread: Id, handle: &str) -> Result<Option<Zeroizing<String>>> {
        let held = self.0.lock().map_err(poisoned("held values"))?;
        Ok(held
            .get(&thread)
            .and_then(|run| run.iter().find(|h| h.handle == handle))
            .map(|h| h.value.clone()))
    }

    /// Forget the value `handle` names in `thread`'s run, once stored.
    pub fn forget(&self, thread: Id, handle: &str) -> Result<()> {
        if let Some(run) = self
            .0
            .lock()
            .map_err(poisoned("held values"))?
            .get_mut(&thread)
        {
            run.retain(|h| h.handle != handle);
        }
        Ok(())
    }

    /// Forget every value `thread`'s run held, because the run ended.
    pub fn discard(&self, thread: Id) -> Result<()> {
        self.0
            .lock()
            .map_err(poisoned("held values"))?
            .remove(&thread);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_holds_values_by_handle_until_it_ends() {
        let held = HeldValues::default();
        let (run, other) = (Id::new_v4(), Id::new_v4());
        let value = Id::new_v4().to_string();
        let handle = held.hold(run, &value).unwrap();
        assert!(a206_leak_scan::redact(&handle).is_none());
        assert_eq!(held.hold(run, &value), Some(handle.clone()));
        // Another run's handle names nothing here.
        assert!(held.get(other, &handle).unwrap().is_none());
        assert_eq!(
            held.get(run, &handle)
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some(value.as_str())
        );
        held.forget(run, &handle).unwrap();
        assert!(held.get(run, &handle).unwrap().is_none());
        let again = held.hold(run, &value).unwrap();
        assert_ne!(again, handle);
        held.discard(run).unwrap();
        assert!(held.get(run, &again).unwrap().is_none());
        // A run holds a bounded number, each of a size the vault stores.
        for _ in 0..MAX_HELD {
            assert!(held.hold(run, &Id::new_v4().to_string()).is_some());
        }
        assert!(held.hold(run, &Id::new_v4().to_string()).is_none());
        assert!(held.hold(other, "").is_none());
        assert!(
            held.hold(other, &"x".repeat(a206_vault::MAX_STORED_VALUE + 1))
                .is_none()
        );
    }
}
