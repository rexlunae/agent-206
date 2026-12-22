//! Structured error types and Connect HTTP+JSON error mapping.
//!
//! Internal errors stay typed with `thiserror` and preserve their cause chains.
//! At the HTTP boundary, [`a206_core::ErrorReport`] and crate-level errors are
//! translated into Connect protocol JSON error envelopes (`code`, `message`,
//! `details`) carrying correlation IDs and redacted cause chains without
//! exposing vault or credential secrets.

use a206_core::{ErrorKind, ErrorReport};
use axum::{
    extract::rejection::BytesRejection,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{
    Engine as _,
    alphabet::STANDARD as BASE64_STANDARD_ALPHABET,
    engine::{
        DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose::STANDARD_NO_PAD,
    },
};
use serde::{Deserialize, Serialize};
use std::error::Error;
use uuid::Uuid;

/// Standard Connect HTTP status code for `canceled` (`499 Client Closed Request`).
const STATUS_CLIENT_CLOSED_REQUEST: StatusCode = match StatusCode::from_u16(499) {
    Ok(code) => code,
    Err(_) => unreachable!(),
};

/// Base64 decoder accepting both unpadded (Connect canonical) and padded standard base64.
const BASE64_DECODER: GeneralPurpose = GeneralPurpose::new(
    &BASE64_STANDARD_ALPHABET,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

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

    /// Standard HTTP status code corresponding to this Connect error code
    /// (`connectrpc.com/docs/protocol/#error-codes`).
    pub const fn http_status(self) -> StatusCode {
        match self {
            Self::Canceled => STATUS_CLIENT_CLOSED_REQUEST,
            Self::Unknown => StatusCode::INTERNAL_SERVER_ERROR,
            Self::InvalidArgument => StatusCode::BAD_REQUEST,
            Self::DeadlineExceeded => StatusCode::GATEWAY_TIMEOUT,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::AlreadyExists | Self::Aborted => StatusCode::CONFLICT,
            Self::PermissionDenied => StatusCode::FORBIDDEN,
            Self::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
            Self::FailedPrecondition => StatusCode::BAD_REQUEST,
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
///
/// Proto3 schema for binary `value` encoding:
/// ```protobuf
/// syntax = "proto3";
/// package agent206.error.v1;
///
/// message ErrorCauseDetail {
///   string kind = 1;
///   string message = 2;
/// }
///
/// message ErrorDetail {
///   string kind = 1;
///   string correlation_id = 2;
///   repeated ErrorCauseDetail causes = 3;
/// }
/// ```
pub const ERROR_DETAIL_TYPE: &str = "agent206.error.v1.ErrorDetail";

/// Errors returned when decoding a [`ConnectErrorDetail`] `value` field.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ErrorDetailDecodeError {
    #[error("unexpected detail type {actual:?}, expected {expected:?}")]
    UnexpectedType { expected: String, actual: String },

    #[error("invalid base64 in Connect error detail value")]
    InvalidBase64(#[from] base64::DecodeError),

    #[error("truncated protobuf wire payload")]
    TruncatedProtobuf,

    #[error("varint overflow in protobuf wire payload")]
    VarintOverflow,

    #[error("invalid protobuf field number 0")]
    InvalidFieldNumber,

    #[error("unsupported protobuf wire type {wire_type}")]
    UnsupportedWireType { wire_type: u64 },

    #[error(
        "unexpected protobuf wire type {actual} for field {field_number} (expected {expected})"
    )]
    UnexpectedWireType {
        field_number: u64,
        expected: u64,
        actual: u64,
    },

    #[error("invalid UTF-8 in protobuf string field")]
    InvalidUtf8(#[from] std::str::Utf8Error),
}

/// One cause entry inside [`AgentErrorDetail`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorCauseDetail {
    pub kind: String,
    pub message: String,
}

impl ErrorCauseDetail {
    /// Encodes this cause into proto3 binary wire format.
    pub fn encode_proto(&self) -> Vec<u8> {
        let mut out = Vec::new();
        proto_encode_string(1, &self.kind, &mut out);
        proto_encode_string(2, &self.message, &mut out);
        out
    }

    /// Decodes a cause from proto3 binary wire format.
    pub fn decode_proto(input: &[u8]) -> Result<Self, ErrorDetailDecodeError> {
        let mut pos = 0usize;
        let mut kind = String::new();
        let mut message = String::new();
        while pos < input.len() {
            let tag = proto_decode_varint(input, &mut pos)?;
            let field_number = tag >> 3;
            let wire_type = tag & 0x07;
            if field_number == 0 {
                return Err(ErrorDetailDecodeError::InvalidFieldNumber);
            }
            match (field_number, wire_type) {
                (1, 2) => kind = proto_decode_string(input, &mut pos)?,
                (2, 2) => message = proto_decode_string(input, &mut pos)?,
                (1 | 2, other) => {
                    return Err(ErrorDetailDecodeError::UnexpectedWireType {
                        field_number,
                        expected: 2,
                        actual: other,
                    });
                }
                (_, wt) => proto_skip_field(wt, input, &mut pos)?,
            }
        }
        Ok(Self { kind, message })
    }
}

/// Structured Agent 206 error detail payload (`agent206.error.v1.ErrorDetail`),
/// serialized into binary protobuf inside [`ConnectErrorDetail::value`] and
/// optionally mirrored as JSON inside [`ConnectErrorDetail::debug`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentErrorDetail {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub causes: Vec<ErrorCauseDetail>,
}

impl AgentErrorDetail {
    /// Encodes this detail into proto3 binary wire format.
    pub fn encode_proto(&self) -> Vec<u8> {
        let mut out = Vec::new();
        proto_encode_string(1, &self.kind, &mut out);
        if let Some(correlation_id) = &self.correlation_id {
            proto_encode_string(2, correlation_id, &mut out);
        }
        for cause in &self.causes {
            let encoded = cause.encode_proto();
            proto_encode_len_delimited(3, &encoded, &mut out);
        }
        out
    }

    /// Decodes an [`AgentErrorDetail`] from proto3 binary wire format.
    pub fn decode_proto(input: &[u8]) -> Result<Self, ErrorDetailDecodeError> {
        let mut pos = 0usize;
        let mut kind = String::new();
        let mut correlation_id = None;
        let mut causes = Vec::new();
        while pos < input.len() {
            let tag = proto_decode_varint(input, &mut pos)?;
            let field_number = tag >> 3;
            let wire_type = tag & 0x07;
            if field_number == 0 {
                return Err(ErrorDetailDecodeError::InvalidFieldNumber);
            }
            match (field_number, wire_type) {
                (1, 2) => kind = proto_decode_string(input, &mut pos)?,
                (2, 2) => {
                    let value = proto_decode_string(input, &mut pos)?;
                    correlation_id = (!value.is_empty()).then_some(value);
                }
                (3, 2) => {
                    let sub = proto_decode_len_delimited(input, &mut pos)?;
                    causes.push(ErrorCauseDetail::decode_proto(sub)?);
                }
                (1..=3, other) => {
                    return Err(ErrorDetailDecodeError::UnexpectedWireType {
                        field_number,
                        expected: 2,
                        actual: other,
                    });
                }
                (_, wt) => proto_skip_field(wt, input, &mut pos)?,
            }
        }
        Ok(Self {
            kind,
            correlation_id,
            causes,
        })
    }
}

/// Connect protocol error detail entry (`type`, unpadded standard base64
/// protobuf `value`, and optional JSON `debug` representation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectErrorDetail {
    #[serde(rename = "type")]
    pub detail_type: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<serde_json::Value>,
}

impl ConnectErrorDetail {
    /// Builds a Connect-compliant error detail for `agent206.error.v1.ErrorDetail`.
    pub fn from_agent_detail(detail: &AgentErrorDetail) -> Self {
        let encoded = detail.encode_proto();
        let value = STANDARD_NO_PAD.encode(encoded);
        let debug = serde_json::to_value(detail).ok();
        Self {
            detail_type: ERROR_DETAIL_TYPE.to_owned(),
            value,
            debug,
        }
    }

    /// Decodes the base64-encoded binary protobuf payload in `value`.
    pub fn decode_value_bytes(&self) -> Result<Vec<u8>, ErrorDetailDecodeError> {
        Ok(BASE64_DECODER.decode(self.value.as_bytes())?)
    }

    /// Decodes `value` as an `agent206.error.v1.ErrorDetail` protobuf message.
    pub fn decode_agent_detail(&self) -> Result<AgentErrorDetail, ErrorDetailDecodeError> {
        if self.detail_type != ERROR_DETAIL_TYPE {
            return Err(ErrorDetailDecodeError::UnexpectedType {
                expected: ERROR_DETAIL_TYPE.to_owned(),
                actual: self.detail_type.clone(),
            });
        }
        let bytes = self.decode_value_bytes()?;
        AgentErrorDetail::decode_proto(&bytes)
    }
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
        Self::from_report_inner(report, None)
    }

    /// Translates an [`ErrorReport`] and guarantees a correlation ID is attached.
    pub fn from_report_with_correlation(report: &ErrorReport, fallback_id: Uuid) -> Self {
        Self::from_report_inner(report, Some(fallback_id))
    }

    fn from_report_inner(report: &ErrorReport, fallback_id: Option<Uuid>) -> Self {
        let code = ConnectCode::from_error_kind(report.kind);
        let causes = report
            .causes()
            .map(|cause| ErrorCauseDetail {
                kind: error_kind_name(cause.kind).to_owned(),
                message: redact_message(&cause.message),
            })
            .collect();
        let detail = AgentErrorDetail {
            kind: error_kind_name(report.kind).to_owned(),
            correlation_id: report.correlation.or(fallback_id).map(|id| id.to_string()),
            causes,
        };
        Self {
            code,
            message: redact_message(&report.message),
            details: vec![ConnectErrorDetail::from_agent_detail(&detail)],
        }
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

    #[error("request body exceeds maximum allowed {max_bytes} bytes")]
    RequestBodyTooLarge {
        max_bytes: usize,
        #[source]
        source: BytesRejection,
    },

    #[error("failed to read request body")]
    RequestBodyRead(#[source] BytesRejection),

    #[error("model alias resolution failed")]
    ModelResolution(#[from] crate::security::ModelResolutionError),

    #[error("invalid request: {reason}")]
    InvalidRequest { reason: String },

    #[error("request deadline exceeded")]
    DeadlineExceeded,

    #[error("restricted or unsupported RPC method: {method}")]
    UnimplementedMethod { method: String },

    #[error("backend operation failed")]
    Backend(#[from] ErrorReport),
}

impl CompatError {
    /// Converts this error into a structured [`ConnectError`] along with its
    /// HTTP status code (preserving transport-level overrides such as `421` and
    /// `415`) and records it via `tracing` with structured fields.
    pub fn into_connect_error(
        self,
        operation: &'static str,
        correlation_id: Uuid,
    ) -> (ConnectError, StatusCode) {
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
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::SealedEnvironment => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::FailedPrecondition.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request refused in sealed environment"
                );
                let connect = ConnectError::new(ConnectCode::FailedPrecondition, self.to_string())
                    .with_detail(compat_detail(
                        "FailedPrecondition",
                        correlation_id,
                        Vec::new(),
                    ));
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::HostNotAllowed => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::PermissionDenied.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request rejected due to host header"
                );
                let connect =
                    ConnectError::new(ConnectCode::PermissionDenied, self.to_string()).with_detail(
                        compat_detail("PermissionDenied", correlation_id, Vec::new()),
                    );
                (connect, StatusCode::MISDIRECTED_REQUEST)
            }
            Self::OriginNotAllowed => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::PermissionDenied.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request rejected due to origin header"
                );
                let connect =
                    ConnectError::new(ConnectCode::PermissionDenied, self.to_string()).with_detail(
                        compat_detail("PermissionDenied", correlation_id, Vec::new()),
                    );
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::Unauthenticated => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::Unauthenticated.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request unauthenticated"
                );
                let connect = ConnectError::new(ConnectCode::Unauthenticated, self.to_string())
                    .with_detail(compat_detail("Unauthenticated", correlation_id, Vec::new()));
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::UnsupportedMediaType => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::InvalidArgument.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request unsupported media type"
                );
                let connect = ConnectError::new(ConnectCode::InvalidArgument, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()));
                (connect, StatusCode::UNSUPPORTED_MEDIA_TYPE)
            }
            Self::InvalidJson(source) => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::InvalidArgument.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request JSON decode failed"
                );
                let connect = ConnectError::new(ConnectCode::InvalidArgument, self.to_string())
                    .with_detail(compat_detail(
                        "InvalidRequest",
                        correlation_id,
                        vec![ErrorCauseDetail {
                            kind: "InvalidRequest".to_owned(),
                            message: redact_message(&source.to_string()),
                        }],
                    ));
                let status = connect.code.http_status();
                (connect, status)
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
                let connect = ConnectError::new(code, err.to_string()).with_detail(compat_detail(
                    "Protocol",
                    correlation_id,
                    Vec::new(),
                ));
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::RequestBodyTooLarge { .. } => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::ResourceExhausted.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request body exceeded configured limit"
                );
                let connect = ConnectError::new(ConnectCode::ResourceExhausted, self.to_string())
                    .with_detail(compat_detail("Protocol", correlation_id, Vec::new()));
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::RequestBodyRead(_) => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::InvalidArgument.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request body read failed"
                );
                let connect = ConnectError::new(ConnectCode::InvalidArgument, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()));
                let status = connect.code.http_status();
                (connect, status)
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
                let connect = ConnectError::new(code, err.to_string()).with_detail(compat_detail(
                    if code == ConnectCode::NotFound {
                        "NotFound"
                    } else {
                        "InvalidRequest"
                    },
                    correlation_id,
                    Vec::new(),
                ));
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::InvalidRequest { .. } => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::InvalidArgument.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request validation failed"
                );
                let connect = ConnectError::new(ConnectCode::InvalidArgument, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()));
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::DeadlineExceeded => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::DeadlineExceeded.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request deadline exceeded"
                );
                let connect = ConnectError::new(ConnectCode::DeadlineExceeded, self.to_string())
                    .with_detail(compat_detail("Timeout", correlation_id, Vec::new()));
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::UnimplementedMethod { .. } => {
                tracing::warn!(
                    operation,
                    code = ConnectCode::Unimplemented.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat request targeted unsupported method"
                );
                let connect = ConnectError::new(ConnectCode::Unimplemented, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()));
                let status = connect.code.http_status();
                (connect, status)
            }
            Self::Config(_) => {
                tracing::error!(
                    operation,
                    code = ConnectCode::FailedPrecondition.as_str(),
                    correlation_id = %correlation_id,
                    error = error_ref,
                    "compat server configuration error"
                );
                let connect = ConnectError::new(ConnectCode::FailedPrecondition, self.to_string())
                    .with_detail(compat_detail("InvalidRequest", correlation_id, Vec::new()));
                let status = connect.code.http_status();
                (connect, status)
            }
        }
    }

    /// Converts this error into an HTTP response with structured Connect JSON
    /// body and records it via `tracing` with structured fields.
    pub fn into_http_response(self, operation: &'static str, correlation_id: Uuid) -> Response {
        let (connect, status) = self.into_connect_error(operation, correlation_id);
        connect.into_response_with_status(status)
    }
}

pub(crate) fn compat_detail(
    kind: &str,
    correlation_id: Uuid,
    causes: Vec<ErrorCauseDetail>,
) -> ConnectErrorDetail {
    ConnectErrorDetail::from_agent_detail(&AgentErrorDetail {
        kind: kind.to_owned(),
        correlation_id: Some(correlation_id.to_string()),
        causes,
    })
}

fn proto_encode_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn proto_encode_len_delimited(field_number: u32, bytes: &[u8], out: &mut Vec<u8>) {
    let tag = ((field_number as u64) << 3) | 2;
    proto_encode_varint(tag, out);
    proto_encode_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn proto_encode_string(field_number: u32, value: &str, out: &mut Vec<u8>) {
    if !value.is_empty() {
        proto_encode_len_delimited(field_number, value.as_bytes(), out);
    }
}

fn proto_decode_varint(input: &[u8], pos: &mut usize) -> Result<u64, ErrorDetailDecodeError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let byte = *input
            .get(*pos)
            .ok_or(ErrorDetailDecodeError::TruncatedProtobuf)?;
        *pos += 1;
        if shift == 63 && byte > 1 {
            return Err(ErrorDetailDecodeError::VarintOverflow);
        }
        result |= ((byte & 0x7f) as u64) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(ErrorDetailDecodeError::VarintOverflow)
}

fn proto_decode_len_delimited<'a>(
    input: &'a [u8],
    pos: &mut usize,
) -> Result<&'a [u8], ErrorDetailDecodeError> {
    let len_u64 = proto_decode_varint(input, pos)?;
    let len = usize::try_from(len_u64).map_err(|_| ErrorDetailDecodeError::TruncatedProtobuf)?;
    if len > input.len().saturating_sub(*pos) {
        return Err(ErrorDetailDecodeError::TruncatedProtobuf);
    }
    let slice = &input[*pos..*pos + len];
    *pos += len;
    Ok(slice)
}

fn proto_decode_string(input: &[u8], pos: &mut usize) -> Result<String, ErrorDetailDecodeError> {
    let bytes = proto_decode_len_delimited(input, pos)?;
    Ok(std::str::from_utf8(bytes)?.to_owned())
}

fn proto_skip_field(
    wire_type: u64,
    input: &[u8],
    pos: &mut usize,
) -> Result<(), ErrorDetailDecodeError> {
    match wire_type {
        0 => {
            proto_decode_varint(input, pos)?;
            Ok(())
        }
        1 => {
            if input.len().saturating_sub(*pos) < 8 {
                return Err(ErrorDetailDecodeError::TruncatedProtobuf);
            }
            *pos += 8;
            Ok(())
        }
        2 => {
            proto_decode_len_delimited(input, pos)?;
            Ok(())
        }
        5 => {
            if input.len().saturating_sub(*pos) < 4 {
                return Err(ErrorDetailDecodeError::TruncatedProtobuf);
            }
            *pos += 4;
            Ok(())
        }
        _ => Err(ErrorDetailDecodeError::UnsupportedWireType { wire_type }),
    }
}

pub const fn error_kind_name(kind: ErrorKind) -> &'static str {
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
        let after_scheme = &rest[prefix_end..];
        let extra_spaces = after_scheme.len() - after_scheme.trim_start_matches(' ').len();
        out.push_str(&after_scheme[..extra_spaces]);
        let after = &after_scheme[extra_spaces..];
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
