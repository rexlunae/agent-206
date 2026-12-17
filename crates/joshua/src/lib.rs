//! Host an embedded Joshua inference engine in this process.
//!
//! Where a configured Joshua instance normally runs `joshua serve` as a child
//! process (local or over SSH), an embedded instance runs the `joshua` crate
//! itself: its `Engine` loads models from the configured directory, and its
//! `axum` router is served on the instance's loopback port by our own Tokio
//! runtime. Everything else — the loopback API, provider registration,
//! catalog discovery, MessagePack negotiation and model load/unload — is
//! unchanged, because the embedded server answers the same API.
//!
//! The engine's blocking work (model loading and inference) runs inside
//! `spawn_blocking`, as Joshua's server already does, so it integrates with
//! async callers without blocking the runtime's worker threads.
#![forbid(unsafe_code)]

#[cfg(unix)]
mod embedded;
#[cfg(unix)]
mod exposure;

#[cfg(unix)]
pub use embedded::{
    EmbeddedError, EmbeddedServer, check, check_daemon, gpu_backends, option_catalog, serve_flags,
};
#[cfg(unix)]
pub use exposure::{KeyCheck, KeyVerdict};
