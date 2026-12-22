//! Host operations used by the document viewers extension, behind a trait so
//! all parsing, formatting and panel logic can be tested natively.
#![forbid(unsafe_code)]

use a206_extension_sdk::{FindResult, HostFailure, host};

pub trait Host {
    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, HostFailure>;
    fn find(&mut self, path: &str, glob: &str, max_results: u32)
    -> Result<FindResult, HostFailure>;
}

/// The gateway, reached through the ABI's host calls.
pub struct Gateway;

impl Host for Gateway {
    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, HostFailure> {
        host::read_file(path)
    }

    fn find(
        &mut self,
        path: &str,
        glob: &str,
        max_results: u32,
    ) -> Result<FindResult, HostFailure> {
        host::find(path, glob, max_results)
    }
}
