#![forbid(unsafe_code)]
//! Extension-private state host calls behind a trait so all swarm logic is
//! tested natively without WASM host globals.

use a206_extension_sdk::{HostFailure, host};

pub trait StateHost {
    fn state_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, HostFailure>;
    fn state_put(&mut self, key: &str, value: Option<&[u8]>) -> Result<(), HostFailure>;
}

/// The gateway, through the ABI's extension-private state host calls.
pub struct Gateway;

impl StateHost for Gateway {
    fn state_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, HostFailure> {
        host::state_get(key)
    }

    fn state_put(&mut self, key: &str, value: Option<&[u8]>) -> Result<(), HostFailure> {
        host::state_put(key, value)
    }
}
