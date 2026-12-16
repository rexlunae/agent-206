//! What the `web_search` host call reads from the gateway: the search
//! services the user configured, and where the vault broker that holds their
//! keys is. The extension host gets this handle, not the gateway itself, so
//! it holds nothing that holds the extension host back.
use super::{Gateway, Paired, Result, poisoned};
use crate::store::Store;
use a206_core::{BrokerPairing, web_search::SearchConfig};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// The gateway's search settings and broker pairing.
pub struct Searcher {
    store: Arc<Mutex<Store>>,
    pairing: Arc<Mutex<Option<Paired>>>,
}
impl Gateway {
    pub(crate) fn searcher(&self) -> Searcher {
        Searcher {
            store: Arc::clone(&self.store),
            pairing: Arc::clone(&self.pairing),
        }
    }
}
impl Searcher {
    /// The configured services, in the user's order.
    pub(crate) fn services(&self) -> Result<Vec<SearchConfig>> {
        Ok(self
            .store
            .lock()
            .map_err(poisoned("state"))?
            .state
            .settings
            .search_services
            .clone())
    }
    /// The profile whose broker holds the keys, and this unlock's pairing.
    pub(crate) fn broker(&self) -> Result<(PathBuf, Option<BrokerPairing>)> {
        let root = self.store.lock().map_err(poisoned("state"))?.root.clone();
        let pairing = self
            .pairing
            .lock()
            .map_err(poisoned("pairing"))?
            .as_ref()
            .map(|paired| paired.pairing.clone());
        Ok((root, pairing))
    }
}
