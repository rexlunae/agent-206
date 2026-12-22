#![forbid(unsafe_code)]
//! Typed errors for the swarm extension, converted to [`GuestError`] only at
//! the ABI export edge.

use a206_extension_sdk::{GuestError, HostFailure};

#[derive(Debug, thiserror::Error)]
pub enum SwarmError {
    /// An argument could not be read as its expected kind.
    #[error(transparent)]
    Argument(GuestError),
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("`{field}` is invalid: {reason}")]
    Invalid {
        field: &'static str,
        reason: &'static str,
    },
    #[error("`{field}` is empty")]
    Empty { field: &'static str },
    #[error("`{field}` exceeds the {max}-byte limit (got {actual} bytes)")]
    TooLong {
        field: &'static str,
        max: usize,
        actual: usize,
    },
    #[error("give either `since` or `seqs`, not both")]
    SinceAndSeqs,
    #[error("board `{0}` does not exist; create it with swarm_init first")]
    BoardNotFound(String),
    #[error("limit reached: {what} cannot exceed {max}")]
    LimitExceeded { what: &'static str, max: usize },
    #[error("stored swarm state for `{key}` could not be decoded")]
    CorruptState {
        key: String,
        #[source]
        source: rmp_serde::decode::Error,
    },
    #[error("stored swarm state for `{key}` uses unsupported schema version {version}")]
    UnsupportedSchema { key: String, version: u32 },
    #[error("could not encode swarm state for `{key}`")]
    EncodeState {
        key: String,
        #[source]
        source: rmp_serde::encode::Error,
    },
    #[error("could not format tool output")]
    FormatOutput(#[source] serde_json::Error),
    #[error(transparent)]
    Host(#[from] HostFailure),
}

impl SwarmError {
    pub fn code(&self) -> &str {
        match self {
            Self::Argument(error) => &error.code,
            Self::Missing(_)
            | Self::Invalid { .. }
            | Self::Empty { .. }
            | Self::TooLong { .. }
            | Self::SinceAndSeqs => "invalid_argument",
            Self::BoardNotFound(_) => "not_found",
            Self::LimitExceeded { .. } => "limit_exceeded",
            Self::CorruptState { .. } | Self::UnsupportedSchema { .. } => "corrupt_state",
            Self::EncodeState { .. } | Self::FormatOutput(_) => "internal",
            Self::Host(failure) => failure.code.as_str(),
        }
    }
}

impl From<SwarmError> for GuestError {
    fn from(error: SwarmError) -> Self {
        match error {
            SwarmError::Argument(error) => error,
            SwarmError::Host(failure) => failure.into(),
            error => GuestError::new(error.code(), error.to_string()),
        }
    }
}
