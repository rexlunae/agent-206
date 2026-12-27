//! Host an embedded Joshua inference engine in this process.
//!
//! Where a configured Joshua instance normally runs `joshua serve` as a child
//! process (local or over SSH), an embedded instance runs the `joshua` crate
//! itself: its `Engine` loads models from the configured directory, and the
//! gateway dispatches directly into Joshua's `axum::Router` in-process via
//! [`EmbeddedHandle`] without binding or traversing a loopback TCP socket.
//! Outside tools (INT-113) are served on an explicit authenticated listener
//! only when `expose` is enabled.
//!
//! The engine's blocking work (model loading and inference) runs inside
//! `spawn_blocking`, as Joshua's server already does, so it integrates with
//! async callers without blocking the runtime's worker threads.
#![forbid(unsafe_code)]

#[cfg(all(unix, not(target_os = "macos"), feature = "cuda"))]
use a206_joshua_linked as _;

#[cfg(unix)]
mod embedded;
#[cfg(unix)]
mod exposure;

#[cfg(unix)]
pub use embedded::{
    EmbeddedDispatchError, EmbeddedError, EmbeddedHandle, EmbeddedServer, check, check_daemon,
    gpu_backends, is_runnable_gguf_header, option_catalog, serve_flags,
};
#[cfg(unix)]
pub use exposure::{KeyCheck, KeyVerdict};
