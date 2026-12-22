//! Optional Local Harness SDK bridge (`agent206 localharness`, `INT-019`).
//!
//! Bridges the `antigravity.localharness` `protojson` lifecycle over either
//! framed standard I/O (`--stdio`, supporting 4-byte little-endian length
//! prefixes and newline-delimited frames) or a loopback-only WebSocket
//! (`--ws-loopback`) authenticated with a per-session random bearer token.
//!
//! Every operation executes strictly through Agent 206's standard `Gateway` /
//! `Client` `Command` API without bypassing grants, approvals or vault
//! isolation. Sealed environments (`ENV-007`) are refused at startup.
#![forbid(unsafe_code)]

pub mod bridge;
pub mod proto;
pub mod stdio;
pub mod ws;

use sha2::{Digest, Sha256};
use std::fmt;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Wire protocol version implemented by this bridge.
pub const PROTOCOL_VERSION: u32 = 1;

/// Logical server name reported in `Initialize` responses.
pub const SERVER_NAME: &str = "agent206-localharness";

/// Crate version reported in `Initialize` responses.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Maximum permitted wire frame / message payload size (2 MiB).
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Default polling interval while streaming gateway turn updates.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Number of cryptographically random bytes in a per-session auth token.
const SESSION_TOKEN_BYTES: usize = 32;

/// Typed errors returned by the local harness bridge.
#[derive(Debug, thiserror::Error)]
pub enum LocalHarnessError {
    #[error("localharness bridge cannot run against a sealed environment (ENV-007)")]
    SealedEnvironment,
    #[error(
        "localharness WebSocket listener must bind to a loopback address (127.0.0.1 or ::1); refused {0}"
    )]
    NonLoopbackBind(SocketAddr),
    #[error("could not generate session authentication token")]
    Entropy(#[source] getrandom::Error),
    #[error("could not bind localharness WebSocket listener on {addr}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("localharness I/O failure")]
    Io(#[source] std::io::Error),
    #[error("frame payload of {size} bytes exceeds the {max}-byte limit")]
    FrameTooLarge { size: usize, max: usize },
    #[error("frame payload is empty")]
    EmptyFrame,
    #[error("WebSocket upgrade did not complete within {0:?}")]
    HandshakeTimeout(Duration),
    #[error("malformed protojson frame")]
    MalformedFrame(#[source] serde_json::Error),
    #[error("WebSocket transport error")]
    WebSocket(#[source] Box<tokio_tungstenite::tungstenite::Error>),
    #[error(transparent)]
    Backend(#[from] bridge::BackendError),
}

/// Refuse to serve a sealed environment (`ENV-007`).
pub fn ensure_unsealed(root: &Path) -> Result<(), LocalHarnessError> {
    if root.join(a206_broker::ENVIRONMENT_MARKER).exists() {
        return Err(LocalHarnessError::SealedEnvironment);
    }
    Ok(())
}

/// Refuse any non-loopback bind address (`127.0.0.1` / `[::1]` only).
pub fn validate_loopback(addr: SocketAddr) -> Result<(), LocalHarnessError> {
    if !addr.ip().is_loopback() {
        return Err(LocalHarnessError::NonLoopbackBind(addr));
    }
    Ok(())
}

/// Per-session random bearer token for loopback WebSocket authentication.
///
/// Stored in zeroizing memory, compared in constant time via SHA-256 +
/// `subtle::ConstantTimeEq`, and redacted in `Debug` output so it never enters
/// logs or error chains.
#[derive(Clone)]
pub struct SessionToken {
    secret: Zeroizing<String>,
}

impl SessionToken {
    /// Generate a fresh 256-bit random session token from OS entropy.
    pub fn generate() -> Result<Self, LocalHarnessError> {
        let mut raw = Zeroizing::new([0u8; SESSION_TOKEN_BYTES]);
        getrandom::fill(&mut *raw).map_err(LocalHarnessError::Entropy)?;
        Ok(Self {
            secret: Zeroizing::new(hex::encode(*raw)),
        })
    }

    /// Expose the raw token string solely for writing the one-time startup
    /// handshake or constructing client authorization headers.
    pub fn as_str(&self) -> &str {
        self.secret.as_str()
    }

    /// Constant-time verification of a presented token string.
    ///
    /// Hashing both inputs with SHA-256 before `subtle::ConstantTimeEq` avoids
    /// even length-based timing side channels.
    pub fn verify(&self, candidate: &str) -> bool {
        if candidate.is_empty() {
            return false;
        }
        let expected_hash = Sha256::digest(self.secret.as_bytes());
        let candidate_hash = Sha256::digest(candidate.as_bytes());
        bool::from(expected_hash.ct_eq(&candidate_hash))
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionToken([REDACTED])")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn int_019_non_loopback_bind_addresses_are_refused() {
        assert!(validate_loopback(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).is_ok());
        assert!(validate_loopback(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8765)).is_ok());

        for forbidden in [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8765),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 8765),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), 8765),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 8765),
        ] {
            let err = validate_loopback(forbidden).unwrap_err();
            assert!(
                matches!(err, LocalHarnessError::NonLoopbackBind(addr) if addr == forbidden),
                "expected NonLoopbackBind for {forbidden}, got {err:?}"
            );
        }
    }

    #[test]
    fn int_019_sealed_environment_is_refused_per_env_007() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_unsealed(dir.path()).is_ok());

        std::fs::write(dir.path().join(a206_broker::ENVIRONMENT_MARKER), b"").unwrap();
        let err = ensure_unsealed(dir.path()).unwrap_err();
        assert!(matches!(err, LocalHarnessError::SealedEnvironment));
    }

    #[test]
    fn int_019_session_token_verifies_constant_time_and_redacts_debug() {
        let first = SessionToken::generate().unwrap();
        let second = SessionToken::generate().unwrap();

        assert_eq!(first.as_str().len(), SESSION_TOKEN_BYTES * 2);
        assert!(first.verify(first.as_str()));
        assert!(!first.verify(second.as_str()));
        assert!(!first.verify(""));
        assert!(!first.verify("short"));

        let debug = format!("{first:?}");
        assert!(debug.contains("REDACTED"), "{debug}");
        assert!(!debug.contains(first.as_str()), "token leaked into Debug");
    }
}
