//! Opt-in Antigravity Connect HTTP+JSON compatibility layer for Agent 206.
//!
//! This crate is 100% self-contained and decoupled from `crates/runtime`.
//! Callers implement [`CompatBackend`] and mount the returned [`axum::Router`]
//! from [`build_router`].

#![forbid(unsafe_code)]

pub mod backend;
pub mod envelope;
pub mod error;
pub mod proto;
pub mod router;
pub mod security;

pub use backend::{
    CatalogModel, CompatBackend, ConversationPatch, CreateConversationParams, HealthStatus,
    ListConversationsParams, ListConversationsResult, LogChunkStream, UpdateConversationParams,
};
pub use envelope::{
    DEFAULT_MAX_FRAME_LEN, EndStreamEnvelope, EnvelopeDecoder, EnvelopeError, EnvelopeFrame,
    FLAG_COMPRESSED, FLAG_DATA, FLAG_END_STREAM, HEADER_LEN, encode_data_json, encode_end_stream,
    encode_frame,
};
pub use error::{
    AgentErrorDetail, CompatError, ConnectCode, ConnectError, ConnectErrorDetail,
    ERROR_DETAIL_TYPE, ErrorCauseDetail, ErrorDetailDecodeError,
};
pub use router::build_router;
pub use security::{
    ANTIGRAVITY_CSRF_HEADER, CODEIUM_CSRF_HEADER, CONNECT_TIMEOUT_HEADER, CompatConfig,
    ExposureMode, LoopbackConfig, ModelResolutionError, RemoteConfig, SecretToken,
    SecurityConfigError, parse_connect_timeout, resolve_model_alias,
};
