//! Structured error types and Connect HTTP+JSON error mapping.
//!
//! Internal errors stay typed with `thiserror` and preserve their cause chains.
//! At the HTTP boundary, [`a206_core::ErrorReport`] and crate-level errors are
//! translated into Connect protocol JSON error envelopes (`code`, `message`,
//! `details`) carrying correlation IDs and redacted cause chains without
//! exposing vault or credential secrets.

use a206_core::{ErrorKind, ErrorReport};
use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::error::Error;
use uuid::Uuid;

/// Connect protocol error codes (`connectrpc.com/docs/protocol/#error-codes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectCode {
    Canceled,
    Unknown,
    InvalidArgument,
    DeadlineExceeded,
    NotFound,
    AlreadyExists,
    PermissionDenied,
    ResourceExhausted,
    FailedPrecondition,
    Aborted,
    OutOfRange,
    Unimplemented,
    Internal,
    Unavailable,
    DataLoss,
    Unauthenticated,
}

impl ConnectCode {
    /// Canonical lowercase snake_case string used on the Connect wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Canceled => "canceled",
            Self::Unknown => "unknown",
            Self::InvalidArgument => "invalid_argument",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::NotFound => "not_found",
            Self::AlreadyExists => "already_exists",
            Self::PermissionDenied => "permission_denied",
            Self::ResourceExhausted => "resource_exhausted",
            Self::FailedPrecondition => "failed_precondition",
            Self::Aborted => "aborted",
            Self::OutOfRange => "out_of_range",
            Self::Unimplemented => "unimplemented",
            Self::Internal => "internal",
            Self::Unavailable => "unavailable",
            Self::DataLoss => "data_loss",
            Self::Unauthenticated => "unauthenticated",
        }
    }

    /// Standard HTTP status code corresponding to this Connect error code.
    pub const fn http_status(self) -> StatusCode {
        match self {
            Self::Canceled => StatusCode::REQUEST_TIMEOUT,
            Self::Unknown => StatusCode::INTERNAL_SERVER_ERROR,
            Self::InvalidArgument => StatusCode::BAD_REQUEST,
            Self::DeadlineExceeded => StatusCode::GATEWAY_TIMEOUT,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::AlreadyExists | Self::Aborted => StatusCode::CONFLICT,
            Self::PermissionDenied => StatusCode::FORBIDDEN,
            Self::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
            Self::FailedPrecondition => StatusCode::PRECONDITION_FAILED,
            Self::OutOfRange => StatusCode::BAD_REQUEST,
            Self::Unimplemented => StatusCode::NOT_IMPLEMENTED,
            Self::Internal | Self::DataLoss => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::Unauthenticated => StatusCode::UNAUTHORIZED,
        }
    }

    /// Maps an Agent 206 [`ErrorKind`] to its Connect error code.
    pub const fn from_error_kind(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::InvalidRequest | ErrorKind::Protocol => Self::InvalidArgument,
            ErrorKind::NotFound => Self::NotFound,
            ErrorKind::Conflict => Self::AlreadyExists,
            ErrorKind::PermissionDenied => Self::PermissionDenied,
            ErrorKind::Unavailable | ErrorKind::Provider => Self::Unavailable,
            ErrorKind::Timeout => Self::DeadlineExceeded,
            ErrorKind::Cancelled => Self::Canceled,
            ErrorKind::Storage | ErrorKind::Internal => Self::Internal,
            ErrorKind::Other => Self::Unknown,
        }
    }
}

/// Stable detail type identifier for Agent 206 structured error reports.
pub const ERROR_DETAIL_TYPE: &str = "agent206.error.v1.ErrorDetail";

/// One cause entry inside [`ConnectErrorDetail`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorCauseDetail {
    pub kind: String,
    pub message: String,
}

/// Structured detail entry attached to a [`ConnectError`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectErrorDetail {
    #[serde(rename = "type")]
    pub detail_type: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub causes: Vec<ErrorCauseDetail>,
}

/// Connect protocol JSON error envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectError {
    pub code: ConnectCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<ConnectErrorDetail>,
}

impl ConnectError {
    /// Builds a Connect error with a redacted message.
    pub fn new(code: ConnectCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: redact_message(&message.into()),
            details: Vec::new(),
        }
    }

    /// Attaches a structured detail entry.
    pub fn with_detail(mut self, detail: ConnectErrorDetail) -> Self {
        self.details.push(detail);
        self
    }

    /// Translates an [`ErrorReport`] into a structured [`ConnectError`],
    /// preserving its correlation ID and cause chain with secret redaction.
    pub fn from_report(report: &ErrorReport) -> Self {
        let code = ConnectCode::from_error_kind(report.kind);
        let causes = report
            .causes()
            .map(|cause| ErrorCauseDetail {
                kind: error_kind_name(cause.kind).to_owned(),
                message: redact_message(&cause.message),
            })
            .collect();
        let detail = ConnectErrorDetail {
            detail_type: ERROR_DETAIL_TYPE.to_owned(),
            kind: error_kind_name(report.kind).to_owned(),
            correlation_id: report.correlation.map(|id| id.to_string()),
            causes,
        };
        Self {
            code,
            message: redact_message(&report.message),
            details: vec![detail],
        }
    }

    /// Translates an [`ErrorReport`] and guarantees a correlation ID is attached.
    pub fn from_report_with_correlation(report: &ErrorReport, fallback_id: Uuid) -> Self {
        let mut error = Self::from_report(report);
        if let Some(detail) = error.details.first_mut()
            && detail.correlation_id.is_none()
        {
            detail.correlation_id = Some(fallback_id.to_string());
        }
        error
    }

    /// Builds an HTTP response with an explicit status override (for example
    /// `421 Misdirected Request` or `415 Unsupported Media Type`) while keeping
    /// a valid Connect JSON error envelope as the body.
    pub fn into_response_with_status(self, status: StatusCode) -> Response {
        match serde_json::to_vec(&self) {
            Ok(body) => {
                let mut response = (status, body).into_response();
                let headers = response.headers_mut();
                headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                headers.insert(
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                );
                headers.insert(
                    header::REFERRER_POLICY,
                    HeaderValue::from_static("no-referrer"),
                );
                response
            }
            Err(err) => {
                let error_ref: &dyn Error = &err;
                tracing::error!(error = error_ref, "failed to encode Connect error envelope");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

impl IntoResponse for ConnectError {
    fn into_response(self) -> Response {
        let status = self.code.http_status();
        self.into_response_with_status(status)
    }
}

/// Top-level typed error for the Antigravity compatibility layer.
#[derive(Debug, thiserror::Error)]
pub enum CompatError {
    #[error("configuration invalid")]
    Config(#[from] crate::security::SecurityConfigError),

    #[error("sealed environments do not expose the Antigravity compatibility API (ENV-007)")]
    SealedEnvironment,

    #[error("request host header is missing or not allowed")]
    HostNotAllowed,

    #[error("cross-origin request rejected")]
    OriginNotAllowed,

    #[error("authentication token is missing or invalid")]
    Unauthenticated,

    #[error("unsupported content type for endpoint")]
    UnsupportedMediaType,

    #[error("invalid JSON request body")]
    InvalidJson(#[source] serde_json::Error),

    #[error("invalid Connect envelope")]
    Envelope(#[from] crate::envelope::EnvelopeError),

    #[error("model alias resolution failed")]
    ModelResolution(#[from] crate::security::ModelResolutionError),

    #[error("invalid request: {reason}")]
    InvalidRequest { reason: String },

    #[error("restricted or unsupported RPC method: {method}")]
    UnimplementedMethod { method: String },

    #[error("backend operation failed")]
    Backend(#[from] ErrorReport),
}

impl CompatError {
    /// Converts this error into an HTTP response with structured Connect JSON
    /// body and records it via `tracing` with structured fields.
    pub fn into_http_response(self, operation: &'static str, correlation_id: Uuid) -> Response {
        let error_ref: &dyn Error = &self;
        match &self {
            Self::Backend(report) => {
                let connect = ConnectError::from_report_with_correlation(report, correlation_id);
                if matches!(report.kind, ErrorKind::Internal | ErrorKind::Storage) {
                    tracing::error!(
                        operation,
                        code = connect.code.as_str(),
                        correlation_id = %correlation_id,
                        error = error_ref,
                        "compat backend operation failed"
                    );
                } else {
                    tracing::warn!(
                        operation,
                        code = connect.code.as_str(),
                        correlation_id = %correlation_id,
                        error = error_ref,
                        "compat backend operation failed"
                    );
                }
                connect.into_response()
            }
            Self::SealedEnvironment => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::FailedPrecondition.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request refused in sealed environment"
                );
                ConnectError::new(ConnectCode::FailedPrecondition, self.to_string())
                    .with_detail(compat_detail(
                        "FailedPrecondition",
                        correlation_id,
                        Vec::new(),
                    ))
                    .into_response()
            }
            Self::HostNotAllowed => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::PermissionDenied.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request rejected due to host header"
                );
                ConnectError::new(ConnectCode::PermissionDenied, self.to_string())
                    .with_detail(compat_detail(
                        "PermissionDenied",
                        correlation_id,
                        Vec::new(),
                    ))
                    .into_response_with_status(StatusCode::MISDIRECTED_REQUEST)
            }
            Self::OriginNotAllowed => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::PermissionDenied.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request rejected due to origin header"
                );
                ConnectError::new(ConnectCode::PermissionDenied, self.to_string())
                    .with_detail(compat_detail(
                        "PermissionDenied",
                        correlation_id,
                        Vec::new(),
                    ))
                    .into_response()
            }
            Self::Unauthenticated => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::Unauthenticated.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request unauthenticated"
                );
                ConnectError::new(ConnectCode::Unauthenticated, self.to_string())
                    .with_detail(compat_detail("Unauthenticated", correlation_id, Vec::new()))
                    .into_response()
            }
            Self::UnsupportedMediaType => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::InvalidArgument.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request unsupported media type"
                );
                ConnectError::new(ConnectCode::InvalidArgument, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()))
                    .into_response_with_status(StatusCode::UNSUPPORTED_MEDIA_TYPE)
            }
            Self::InvalidJson(source) => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::InvalidArgument.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request JSON decode failed"
                );
                ConnectError::new(ConnectCode::InvalidArgument, self.to_string())
                    .with_detail(compat_detail(
                        "InvalidRequest",
                        correlation_id,
                        vec![ErrorCauseDetail {
                            kind: "InvalidRequest".to_owned(),
                            message: redact_message(&source.to_string()),
                        }],
                    ))
                    .into_response()
            }
            Self::Envelope(err) => {
                let code = err.connect_code();
                tracing::warn!(
                    operation,
                    code = code.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat envelope decode failed"
                );
                ConnectError::new(code, err.to_string())
                    .with_detail(compat_detail("Protocol", correlation_id, Vec::new()))
                    .into_response()
            }
            Self::ModelResolution(err) => {
                let code = err.connect_code();
                tracing::warn!(
                    operation,
                    code = code.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat model alias resolution failed"
                );
                ConnectError::new(code, err.to_string())
                    .with_detail(compat_detail(
                        if code == ConnectCode::NotFound {
                            "NotFound"
                        } else {
                            "InvalidRequest"
                        },
                        correlation_id,
                        Vec::new(),
                    ))
                    .into_response()
            }
            Self::InvalidRequest { .. } => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::InvalidArgument.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request validation failed"
                );
                ConnectError::new(ConnectCode::InvalidArgument, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()))
                    .into_response()
            }
            Self::UnimplementedMethod { .. } => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::Unimplemented.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request targeted unsupported method"
                );
                ConnectError::new(ConnectCode::Unimplemented, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()))
                    .into_response()
            }
            Self::Config(_) => {
                tracing::error!(
                    operation,
                    code = ConnectCode::FailedPrecondition.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat server configuration error"
                );
                ConnectError::new(ConnectCode::FailedPrecondition, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()))
                    .into_response()
            }
        }
    }
}

fn compat_detail(
    kind: &str,
    correlation_id: Uuid,
    causes: Vec<ErrorCauseDetail>,
) -> ConnectErrorDetail {
    ConnectErrorDetail {
        detail_type: ERROR_DETAIL_TYPE.to_owned(),
        kind: kind.to_owned(),
        correlation_id: Some(correlation_id.to_string()),
        causes,
    }
}

const fn error_kind_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::InvalidRequest => "InvalidRequest",
        ErrorKind::NotFound => "NotFound",
        ErrorKind::Conflict => "Conflict",
        ErrorKind::PermissionDenied => "PermissionDenied",
        ErrorKind::Unavailable => "Unavailable",
        ErrorKind::Timeout => "Timeout",
        ErrorKind::Cancelled => "Cancelled",
        ErrorKind::Protocol => "Protocol",
        ErrorKind::Provider => "Provider",
        ErrorKind::Storage => "Storage",
        ErrorKind::Internal => "Internal",
        ErrorKind::Other => "Other",
    }
}

/// Defensively redacts bearer tokens, URL query secrets, and common header
/// secret patterns before a message crosses the HTTP boundary.
pub(crate) fn redact_message(input: &str) -> String {
    let mut output = redact_bearer_tokens(input);
    output = redact_sensitive_kv(&output);
    output
}

fn redact_bearer_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = find_ascii_case_insensitive(rest, "bearer ") {
        let prefix_end = idx + "bearer ".len();
        out.push_str(&rest[..prefix_end]);
        let after = &rest[prefix_end..];
        let token_len = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | '}'))
            .unwrap_or(after.len());
        if token_len > 0 {
            out.push_str("<redacted>");
            rest = &after[token_len..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_sensitive_kv(input: &str) -> String {
    const KEYS: [&str; 6] = [
        "token=",
        "api_key=",
        "apikey=",
        "secret=",
        "password=",
        "authorization=",
    ];
    let mut current = input.to_owned();
    for key in KEYS {
        let mut next = String::with_capacity(current.len());
        let mut rest = current.as_str();
        while let Some(idx) = find_ascii_case_insensitive(rest, key) {
            let prefix_end = idx + key.len();
            next.push_str(&rest[..prefix_end]);
            let after = &rest[prefix_end..];
            let value_len = after
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';' | ')' | '}')
                })
                .unwrap_or(after.len());
            if value_len > 0 {
                next.push_str("<redacted>");
                rest = &after[value_len..];
            } else {
                rest = after;
            }
        }
        next.push_str(rest);
        current = next;
    }
    current
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    for start in 0..=(h.len() - n.len()) {
        if h[start..start + n.len()]
            .iter()
            .zip(n.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(start);
        }
    }
    None
}
