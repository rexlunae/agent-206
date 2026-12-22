//! Headless CLI NDJSON (`stream-json`) I/O and `--json-schema` output validation (`INT-019`).
//!
//! All conversation turns, steering messages, and cancellations execute through
//! the standard gateway `Client` API without bypassing gateway policy or vault
//! boundaries.
use a206_core::{
    ApprovalRequest, Capability, CodingBackend, Command, ErrorKind, ErrorReport, Event, EventKind,
    Id, Ignore, ImageAttachment, Mode, Reply, Role, RunState, Thread, ToolCall, ToolCallState,
    Usage,
};
use a206_runtime::client::{Client, ClientError};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Number, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, ReadBuf};

/// Wire schema version emitted on every NDJSON output event.
pub const STREAM_SCHEMA_VERSION: u32 = 1;
/// Maximum byte length of one NDJSON input line on stdin (256 KiB).
pub const MAX_NDJSON_LINE_BYTES: usize = 256 * 1024;
/// Maximum byte size of a `--json-schema` file (256 KiB).
pub const MAX_SCHEMA_BYTES: usize = 256 * 1024;
/// Maximum nesting depth allowed in a JSON Schema or validated JSON instance.
pub const MAX_SCHEMA_DEPTH: usize = 64;
/// Maximum number of validation failures reported per response.
pub const MAX_VIOLATIONS: usize = 32;
/// Maximum number of follow-up `user_message` inputs buffered while a turn is active.
pub const MAX_QUEUED_USER_MESSAGES: usize = 16;
/// Maximum tool output bytes carried in one `tool_result` NDJSON event.
const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;
/// How often a streaming turn checks the gateway journal for changes.
const POLL_INTERVAL: Duration = Duration::from_millis(150);
/// Faster poll interval while waiting to confirm admission for a pending cancellation.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// How `agent206 chat` reads user input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum InputFormat {
    /// Positional `TEXT` argument (single turn).
    #[default]
    Text,
    /// Newline-delimited JSON objects on stdin (`user_message`, `steer`, `cancel`).
    #[value(name = "stream-json")]
    StreamJson,
}

/// How `agent206 chat` writes output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// Default TOML thread reply on stdout.
    #[default]
    Text,
    /// Newline-delimited JSON lifecycle and delta events on stdout.
    #[value(name = "stream-json")]
    StreamJson,
}

/// One NDJSON input command accepted on stdin in `--input-format stream-json` mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamInput {
    UserMessage { text: String },
    Steer { text: String },
    Cancel,
}

/// One NDJSON output line emitted to stdout in `--output-format stream-json` mode.
///
/// Events are written by this crate and consumed as JSON text by clients; they
/// are not deserialized here because [`StructuredOutput`] keeps raw JSON text.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StreamEvent {
    pub schema_version: u32,
    pub thread_id: Id,
    #[serde(flatten)]
    pub payload: StreamEventPayload,
}

impl StreamEvent {
    pub fn new(thread_id: Id, payload: StreamEventPayload) -> Self {
        Self {
            schema_version: STREAM_SCHEMA_VERSION,
            thread_id,
            payload,
        }
    }

    /// Serialize this event as a single-line JSON object without a trailing newline.
    pub fn to_json_line(&self) -> Result<String, NdjsonError> {
        serde_json::to_string(self).map_err(NdjsonError::Serialize)
    }
}

/// Payload variants for [`StreamEvent`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEventPayload {
    SessionInit {
        title: String,
        mode: Mode,
        backend: CodingBackend,
        #[serde(skip_serializing_if = "Option::is_none")]
        json_schema: Option<bool>,
    },
    TurnStart {
        turn: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<Id>,
    },
    TextDelta {
        message_id: Id,
        delta: String,
    },
    TextReplace {
        message_id: Id,
        text: String,
    },
    ReasoningDelta {
        message_id: Id,
        delta: String,
    },
    ReasoningReplace {
        message_id: Id,
        text: String,
    },
    ToolCall {
        message_id: Id,
        call_id: String,
        tool: String,
        arguments: Value,
        digest: String,
        state: ToolCallState,
    },
    ToolResult {
        message_id: Id,
        call_id: String,
        tool: String,
        state: ToolCallState,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<ErrorReport>,
    },
    ApprovalRequired {
        approval_id: Id,
        message_id: Id,
        call_id: String,
        tool: String,
        arguments: Value,
        digest: String,
        capabilities: BTreeSet<Capability>,
    },
    TurnComplete {
        turn: u64,
        state: RunState,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<Id>,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
        #[serde(skip_serializing_if = "Option::is_none")]
        structured_output: Option<StructuredOutput>,
    },
    Error {
        error: ErrorReport,
    },
}

/// A schema-validated assistant response, kept as compact JSON text.
///
/// Built from the validated `ExactJson` tree so duplicate object keys are
/// collapsed to the exact members that were validated while numeric literals
/// remain intact; a round trip through `serde_json::Value` would store
/// decimal-form numbers as `f64`.
#[derive(Debug, Clone, Serialize)]
#[serde(transparent)]
pub struct StructuredOutput(Box<RawValue>);

impl StructuredOutput {
    /// Serialize a validated `ExactJson` tree into compact single-line JSON,
    /// preserving exact numeric literals and emitting only the validated
    /// deduplicated object members.
    fn from_exact(value: &ExactJson) -> Result<Self, serde_json::Error> {
        RawValue::from_string(value.to_compact_json()).map(Self)
    }

    /// The compact JSON text emitted on the wire.
    pub fn get(&self) -> &str {
        self.0.get()
    }
}

impl PartialEq for StructuredOutput {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

/// Why a JSON Schema file or validated assistant response failed.
#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error("could not read JSON Schema file {path}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("JSON Schema file {path} exceeds the {max_bytes}-byte limit")]
    FileTooLarge { path: PathBuf, max_bytes: usize },
    #[error("JSON Schema is not valid JSON")]
    InvalidJson(#[source] serde_json::Error),
    #[error("invalid JSON Schema at {path}: {reason}")]
    InvalidSchema {
        path: String,
        reason: SchemaSyntaxReason,
    },
    #[error("JSON Schema nesting exceeds {max_depth} levels at {path}")]
    NestingTooDeep { path: String, max_depth: usize },
    #[error("assistant response is not valid JSON")]
    OutputNotJson(#[source] serde_json::Error),
    #[error("assistant response failed JSON Schema validation: {}", format_violations(.violations))]
    ValidationFailed { violations: Vec<SchemaViolation> },
}

/// Specific syntax failure found while compiling a JSON Schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaSyntaxReason {
    SchemaMustBeObjectOrBool,
    InvalidTypeKeyword,
    UnknownTypeName(String),
    RequiredMustBeStringArray,
    PropertiesMustBeObject,
    EnumMustBeNonEmptyArray,
    NonNegativeIntegerExpected(&'static str),
    FiniteNumberExpected(&'static str),
    SubschemaArrayMustBeNonEmpty(&'static str),
    UnsupportedKeyword(String),
}

impl fmt::Display for SchemaSyntaxReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SchemaMustBeObjectOrBool => f.write_str("schema must be an object or boolean"),
            Self::InvalidTypeKeyword => {
                f.write_str("`type` must be a type name or a non-empty array of type names")
            }
            Self::UnknownTypeName(name) => write!(f, "unknown JSON Schema type \"{name}\""),
            Self::RequiredMustBeStringArray => {
                f.write_str("`required` must be an array of strings")
            }
            Self::PropertiesMustBeObject => f.write_str("`properties` must be an object"),
            Self::EnumMustBeNonEmptyArray => f.write_str("`enum` must be a non-empty array"),
            Self::NonNegativeIntegerExpected(keyword) => {
                write!(f, "`{keyword}` must be a non-negative integer")
            }
            Self::FiniteNumberExpected(keyword) => write!(f, "`{keyword}` must be a finite number"),
            Self::SubschemaArrayMustBeNonEmpty(keyword) => {
                write!(f, "`{keyword}` must be a non-empty array of schemas")
            }
            Self::UnsupportedKeyword(keyword) => {
                write!(f, "unsupported JSON Schema keyword `{keyword}`")
            }
        }
    }
}

/// One validation failure at a JSON Pointer path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaViolation {
    pub path: String,
    pub message: String,
}

fn format_violations(violations: &[SchemaViolation]) -> String {
    violations
        .iter()
        .map(|v| format!("{}: {}", display_path(&v.path), v.message))
        .collect::<Vec<_>>()
        .join("; ")
}

fn display_path(path: &str) -> &str {
    if path.is_empty() { "/" } else { path }
}

fn join_pointer(base: &str, segment: &str) -> String {
    let mut out = String::with_capacity(base.len() + segment.len() + 1);
    out.push_str(base);
    out.push('/');
    for ch in segment.chars() {
        match ch {
            '~' => out.push_str("~0"),
            '/' => out.push_str("~1"),
            other => out.push(other),
        }
    }
    out
}

/// Failures raised by the NDJSON headless CLI layer.
#[derive(Debug, thiserror::Error)]
pub enum NdjsonError {
    #[error("{0}")]
    InvalidArguments(&'static str),
    #[error("failed to read NDJSON input from stdin")]
    InputIo(#[source] std::io::Error),
    #[error("failed to write output to stdout")]
    OutputIo(#[source] std::io::Error),
    #[error("failed to serialize output")]
    Serialize(#[source] serde_json::Error),
    #[error("failed to format TOML output")]
    TomlFormat(#[source] toml::ser::Error),
    #[error("NDJSON input line exceeds the {max_bytes}-byte limit")]
    LineTooLong { max_bytes: usize },
    #[error("malformed NDJSON input on line {line}")]
    InvalidInputJson {
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("too many queued user_message inputs (limit: {max_queued})")]
    InputQueueFull { max_queued: usize },
    #[error(transparent)]
    Schema(#[from] SchemaError),
    #[error("gateway client error")]
    Gateway(#[from] ClientError),
    #[error(transparent)]
    GatewayReply(#[from] ErrorReport),
    #[error("gateway returned an unexpected reply (expected {expected})")]
    UnexpectedReply { expected: &'static str },
    #[error("conversation {0} was not found")]
    ThreadNotFound(Id),
    #[error("turn failed")]
    RunFailed(#[source] ErrorReport),
    #[error("turn was cancelled")]
    RunCancelled,
    #[error("background send task failed")]
    TaskJoin(#[from] tokio::task::JoinError),
}

impl NdjsonError {
    /// Convert this typed error into a structured, redacted [`ErrorReport`].
    pub fn to_error_report(&self) -> ErrorReport {
        match self {
            Self::GatewayReply(report) | Self::RunFailed(report) => report.clone(),
            Self::Gateway(client_error) => a206_runtime::error::report(client_error),
            other => ErrorReport::capture(other, classify_ndjson_error),
        }
    }
}

fn classify_ndjson_error(error: &(dyn std::error::Error + 'static)) -> Option<ErrorKind> {
    if let Some(schema) = error.downcast_ref::<SchemaError>() {
        return Some(match schema {
            SchemaError::ReadFile { source, .. }
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                ErrorKind::NotFound
            }
            SchemaError::ReadFile { .. } => ErrorKind::InvalidRequest,
            SchemaError::FileTooLarge { .. }
            | SchemaError::InvalidJson(_)
            | SchemaError::InvalidSchema { .. }
            | SchemaError::NestingTooDeep { .. }
            | SchemaError::OutputNotJson(_)
            | SchemaError::ValidationFailed { .. } => ErrorKind::InvalidRequest,
        });
    }
    let ndjson = error.downcast_ref::<NdjsonError>()?;
    Some(match ndjson {
        NdjsonError::InvalidArguments(_)
        | NdjsonError::LineTooLong { .. }
        | NdjsonError::InvalidInputJson { .. } => ErrorKind::InvalidRequest,
        NdjsonError::InputQueueFull { .. } => ErrorKind::Conflict,
        NdjsonError::ThreadNotFound(_) => ErrorKind::NotFound,
        NdjsonError::RunCancelled => ErrorKind::Cancelled,
        NdjsonError::UnexpectedReply { .. } => ErrorKind::Protocol,
        NdjsonError::InputIo(_) | NdjsonError::OutputIo(_) => ErrorKind::Unavailable,
        NdjsonError::Serialize(_) | NdjsonError::TomlFormat(_) | NdjsonError::TaskJoin(_) => {
            ErrorKind::Internal
        }
        NdjsonError::Schema(inner) => return classify_ndjson_error(inner),
        NdjsonError::Gateway(_) | NdjsonError::GatewayReply(_) | NdjsonError::RunFailed(_) => {
            return None;
        }
    })
}

/// JSON Schema primitive types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonType {
    Null,
    Boolean,
    Object,
    Array,
    Number,
    Integer,
    String,
}

impl JsonType {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "null" => Some(Self::Null),
            "boolean" => Some(Self::Boolean),
            "object" => Some(Self::Object),
            "array" => Some(Self::Array),
            "number" => Some(Self::Number),
            "integer" => Some(Self::Integer),
            "string" => Some(Self::String),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Boolean => "boolean",
            Self::Object => "object",
            Self::Array => "array",
            Self::Number => "number",
            Self::Integer => "integer",
            Self::String => "string",
        }
    }

    fn matches(self, value: &ExactJson) -> bool {
        match self {
            Self::Null => matches!(value, ExactJson::Null),
            Self::Boolean => matches!(value, ExactJson::Bool(_)),
            Self::Object => matches!(value, ExactJson::Object(_)),
            Self::Array => matches!(value, ExactJson::Array(_)),
            Self::Number => matches!(value, ExactJson::Number(_)),
            Self::Integer => matches!(value, ExactJson::Number(n) if n.is_integer()),
            Self::String => matches!(value, ExactJson::String(_)),
        }
    }
}

/// Exact normalized decimal representation of a finite JSON number.
///
/// Any non-zero value is normalized to `(-1)^negative * (d_0.d_1...d_{k-1}) * 10^exp`
/// with no leading or trailing zeros in `digits`. Zero is normalized to
/// `negative = false`, `digits = ""`, `exp = 0`.
#[derive(Debug, Clone)]
struct ExactNumber {
    negative: bool,
    digits: String,
    exp: i128,
    raw: String,
}

impl ExactNumber {
    fn zero(raw: String) -> Self {
        Self {
            negative: false,
            digits: String::new(),
            exp: 0,
            raw,
        }
    }

    fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    fn parse_json_str(raw: &str) -> Option<Self> {
        let bytes = raw.as_bytes();
        let mut idx = 0;
        let negative = if bytes.get(idx) == Some(&b'-') {
            idx += 1;
            true
        } else {
            false
        };
        let int_start = idx;
        while bytes.get(idx).is_some_and(u8::is_ascii_digit) {
            idx += 1;
        }
        let int_part = &raw[int_start..idx];
        if int_part.is_empty() {
            return None;
        }
        let frac_part = if bytes.get(idx) == Some(&b'.') {
            idx += 1;
            let frac_start = idx;
            while bytes.get(idx).is_some_and(u8::is_ascii_digit) {
                idx += 1;
            }
            let frac = &raw[frac_start..idx];
            if frac.is_empty() {
                return None;
            }
            frac
        } else {
            ""
        };
        let explicit_exp: i128 = if matches!(bytes.get(idx), Some(b'e' | b'E')) {
            idx += 1;
            let exp_start = idx;
            if matches!(bytes.get(idx), Some(b'+' | b'-')) {
                idx += 1;
            }
            let digits_start = idx;
            while bytes.get(idx).is_some_and(u8::is_ascii_digit) {
                idx += 1;
            }
            if idx == digits_start {
                return None;
            }
            raw[exp_start..idx].parse::<i128>().ok()?
        } else {
            0
        };
        if idx != bytes.len() {
            return None;
        }

        let mut combined = String::with_capacity(int_part.len() + frac_part.len());
        combined.push_str(int_part);
        combined.push_str(frac_part);

        let Some(first_nz) = combined.bytes().position(|b| b != b'0') else {
            return Some(Self::zero(raw.to_owned()));
        };
        let last_nz = combined.bytes().rposition(|b| b != b'0')?;
        let digits = combined[first_nz..=last_nz].to_owned();
        let int_len = i128::try_from(int_part.len()).ok()?;
        let lead_pos = i128::try_from(first_nz).ok()?;
        let exp = int_len
            .checked_sub(1)?
            .checked_sub(lead_pos)?
            .checked_add(explicit_exp)?;

        Some(Self {
            negative,
            digits,
            exp,
            raw: raw.to_owned(),
        })
    }

    fn from_u64(value: u64) -> Self {
        let raw = value.to_string();
        if value == 0 {
            return Self::zero(raw);
        }
        let exp = (raw.len() - 1) as i128;
        let digits = raw.trim_end_matches('0').to_owned();
        Self {
            negative: false,
            digits,
            exp,
            raw,
        }
    }

    fn from_i64(value: i64) -> Self {
        if value >= 0 {
            return Self::from_u64(value as u64);
        }
        let raw = value.to_string();
        let magnitude = value.unsigned_abs().to_string();
        let exp = (magnitude.len() - 1) as i128;
        let digits = magnitude.trim_end_matches('0').to_owned();
        Self {
            negative: true,
            digits,
            exp,
            raw,
        }
    }

    fn from_serde_number(n: &Number) -> Option<Self> {
        if let Some(u) = n.as_u64() {
            return Some(Self::from_u64(u));
        }
        if let Some(i) = n.as_i64() {
            return Some(Self::from_i64(i));
        }
        let f = n.as_f64().filter(|f| f.is_finite())?;
        // Every finite integer-valued IEEE 754 f64 in [i64::MIN, 2^64) is an
        // exact i64 or u64. Converting directly avoids `ryu` shortest-decimal
        // rounding (e.g., 2^64 - 2048 printing as 18446744073709550000).
        const TWO_POW_64: f64 = 18446744073709551616.0;
        const I64_MIN_F64: f64 = -9223372036854775808.0;
        if f.fract() == 0.0 && (I64_MIN_F64..TWO_POW_64).contains(&f) {
            if f < 0.0 {
                return Some(Self::from_i64(f as i64));
            }
            return Some(Self::from_u64(f as u64));
        }
        Self::parse_json_str(&n.to_string())
    }

    fn is_integer(&self) -> bool {
        if self.is_zero() {
            return true;
        }
        let sig_len = i128::try_from(self.digits.len()).unwrap_or(i128::MAX);
        self.exp >= sig_len - 1
    }

    fn as_u64(&self) -> Option<u64> {
        if self.is_zero() {
            return Some(0);
        }
        if self.negative || !self.is_integer() || self.exp > 19 {
            return None;
        }
        let total_digits = usize::try_from(self.exp + 1).ok()?;
        let mut acc: u64 = 0;
        for idx in 0..total_digits {
            let digit = self
                .digits
                .as_bytes()
                .get(idx)
                .map_or(0u64, |b| u64::from(b - b'0'));
            acc = acc.checked_mul(10)?.checked_add(digit)?;
        }
        Some(acc)
    }
}

impl PartialEq for ExactNumber {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for ExactNumber {}

impl PartialOrd for ExactNumber {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ExactNumber {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_zero(), other.is_zero()) {
            (true, true) => return Ordering::Equal,
            (true, false) => {
                return if other.negative {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            (false, true) => {
                return if self.negative {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            (false, false) => {}
        }
        if self.negative != other.negative {
            return if self.negative {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let mag_cmp = self
            .exp
            .cmp(&other.exp)
            .then_with(|| self.digits.cmp(&other.digits));
        if self.negative {
            mag_cmp.reverse()
        } else {
            mag_cmp
        }
    }
}

impl fmt::Display for ExactNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// JSON value tree preserving exact numeric literals for schema compilation and validation.
#[derive(Debug, Clone)]
enum ExactJson {
    Null,
    Bool(bool),
    Number(ExactNumber),
    String(String),
    Array(Vec<ExactJson>),
    Object(BTreeMap<String, ExactJson>),
}

impl ExactJson {
    fn from_serde_value(value: &Value) -> Option<Self> {
        match value {
            Value::Null => Some(Self::Null),
            Value::Bool(b) => Some(Self::Bool(*b)),
            Value::Number(n) => ExactNumber::from_serde_number(n).map(Self::Number),
            Value::String(s) => Some(Self::String(s.clone())),
            Value::Array(items) => items
                .iter()
                .map(Self::from_serde_value)
                .collect::<Option<Vec<_>>>()
                .map(Self::Array),
            Value::Object(map) => {
                let mut out = BTreeMap::new();
                for (k, v) in map {
                    out.insert(k.clone(), Self::from_serde_value(v)?);
                }
                Some(Self::Object(out))
            }
        }
    }

    fn parse_str(input: &str) -> Option<Self> {
        let mut parser = ExactJsonParser {
            input,
            bytes: input.as_bytes(),
            pos: 0,
        };
        let value = parser.parse_value(0)?;
        parser.skip_ws();
        if parser.pos == parser.bytes.len() {
            Some(value)
        } else {
            None
        }
    }

    fn write_compact_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(n) => out.push_str(&n.raw),
            Self::String(s) => {
                if let Ok(encoded) = serde_json::to_string(s) {
                    out.push_str(&encoded);
                }
            }
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_compact_json(out);
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Ok(encoded_key) = serde_json::to_string(k) {
                        out.push_str(&encoded_key);
                    }
                    out.push(':');
                    v.write_compact_json(out);
                }
                out.push('}');
            }
        }
    }

    fn to_compact_json(&self) -> String {
        let mut out = String::new();
        self.write_compact_json(&mut out);
        out
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_number(&self) -> Option<&ExactNumber> {
        match self {
            Self::Number(n) => Some(n),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[ExactJson]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&BTreeMap<String, ExactJson>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }
}

impl fmt::Display for ExactJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_compact_json())
    }
}

const MAX_EXACT_PARSE_DEPTH: usize = 128;

struct ExactJsonParser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ExactJsonParser<'a> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self, depth: usize) -> Option<ExactJson> {
        if depth > MAX_EXACT_PARSE_DEPTH {
            return None;
        }
        self.skip_ws();
        match *self.bytes.get(self.pos)? {
            b'n' => {
                if self.input[self.pos..].starts_with("null") {
                    self.pos += 4;
                    Some(ExactJson::Null)
                } else {
                    None
                }
            }
            b't' => {
                if self.input[self.pos..].starts_with("true") {
                    self.pos += 4;
                    Some(ExactJson::Bool(true))
                } else {
                    None
                }
            }
            b'f' => {
                if self.input[self.pos..].starts_with("false") {
                    self.pos += 5;
                    Some(ExactJson::Bool(false))
                } else {
                    None
                }
            }
            b'"' => self.parse_string().map(ExactJson::String),
            b'[' => self.parse_array(depth + 1),
            b'{' => self.parse_object(depth + 1),
            b'-' | b'0'..=b'9' => self.parse_number().map(ExactJson::Number),
            _ => None,
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        let start = self.pos;
        if self.bytes.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut escaped = false;
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                return serde_json::from_str::<String>(&self.input[start..self.pos]).ok();
            }
        }
        None
    }

    fn parse_number(&mut self) -> Option<ExactNumber> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match *self.bytes.get(self.pos)? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => {
                self.pos += 1;
                while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return None;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return None;
            }
        }
        ExactNumber::parse_json_str(&self.input[start..self.pos])
    }

    fn parse_array(&mut self, depth: usize) -> Option<ExactJson> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Some(ExactJson::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match *self.bytes.get(self.pos)? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(ExactJson::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Option<ExactJson> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Some(ExactJson::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return None;
            }
            self.pos += 1;
            let value = self.parse_value(depth)?;
            map.insert(key, value);
            self.skip_ws();
            match *self.bytes.get(self.pos)? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(ExactJson::Object(map));
                }
                _ => return None,
            }
        }
    }
}

fn json_equals(left: &ExactJson, right: &ExactJson) -> bool {
    match (left, right) {
        (ExactJson::Null, ExactJson::Null) => true,
        (ExactJson::Bool(a), ExactJson::Bool(b)) => a == b,
        (ExactJson::Number(a), ExactJson::Number(b)) => a == b,
        (ExactJson::String(a), ExactJson::String(b)) => a == b,
        (ExactJson::Array(a), ExactJson::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| json_equals(x, y))
        }
        (ExactJson::Object(a), ExactJson::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|other| json_equals(v, other)))
        }
        _ => false,
    }
}

fn value_type_label(value: &ExactJson) -> &'static str {
    match value {
        ExactJson::Null => "null",
        ExactJson::Bool(_) => "boolean",
        ExactJson::Number(n) if n.is_integer() => "integer",
        ExactJson::Number(_) => "number",
        ExactJson::String(_) => "string",
        ExactJson::Array(_) => "array",
        ExactJson::Object(_) => "object",
    }
}

#[derive(Debug, Clone)]
enum AdditionalProperties {
    Allow,
    Disallow,
    Schema(Box<CompiledSchema>),
}

#[derive(Debug, Clone)]
enum ItemsSchema {
    All(Box<CompiledSchema>),
    Tuple(Vec<CompiledSchema>),
}

#[derive(Debug, Clone)]
enum CompiledSchema {
    Bool(bool),
    Object(Box<ObjectSchema>),
}

#[derive(Debug, Clone, Default)]
struct ObjectSchema {
    types: Option<Vec<JsonType>>,
    const_value: Option<ExactJson>,
    enum_values: Option<Vec<ExactJson>>,
    min_length: Option<u64>,
    max_length: Option<u64>,
    minimum: Option<ExactNumber>,
    maximum: Option<ExactNumber>,
    exclusive_minimum: Option<ExactNumber>,
    exclusive_maximum: Option<ExactNumber>,
    min_items: Option<u64>,
    max_items: Option<u64>,
    items: Option<ItemsSchema>,
    required: Vec<String>,
    properties: BTreeMap<String, CompiledSchema>,
    additional_properties: Option<AdditionalProperties>,
    all_of: Option<Vec<CompiledSchema>>,
    any_of: Option<Vec<CompiledSchema>>,
    one_of: Option<Vec<CompiledSchema>>,
}

/// A compiled, bounded JSON Schema (Draft-07 / Draft 2020-12 subset) ready for validation.
#[derive(Debug, Clone)]
pub struct JsonSchema {
    raw: String,
    compiled: CompiledSchema,
}

impl JsonSchema {
    /// Load and validate a JSON Schema file up to [`MAX_SCHEMA_BYTES`].
    pub fn load_file(path: &Path) -> Result<Self, SchemaError> {
        let file = std::fs::File::open(path).map_err(|source| SchemaError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?;
        let mut bytes = Vec::new();
        let limit = (MAX_SCHEMA_BYTES as u64).saturating_add(1);
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(|source| SchemaError::ReadFile {
                path: path.to_path_buf(),
                source,
            })?;
        if bytes.len() > MAX_SCHEMA_BYTES {
            return Err(SchemaError::FileTooLarge {
                path: path.to_path_buf(),
                max_bytes: MAX_SCHEMA_BYTES,
            });
        }
        let text = String::from_utf8(bytes).map_err(|error| SchemaError::ReadFile {
            path: path.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, error),
        })?;
        Self::parse_str(&text)
    }

    /// Parse and compile a JSON Schema from JSON text, preserving exact numeric literals.
    pub fn parse_str(text: &str) -> Result<Self, SchemaError> {
        let value: Value = serde_json::from_str(text).map_err(SchemaError::InvalidJson)?;
        let exact = ExactJson::parse_str(text)
            .or_else(|| ExactJson::from_serde_value(&value))
            .ok_or(SchemaError::InvalidSchema {
                path: "/".to_owned(),
                reason: SchemaSyntaxReason::SchemaMustBeObjectOrBool,
            })?;
        Self::from_exact(&exact)
    }

    /// Compile a JSON Schema from a parsed [`serde_json::Value`].
    #[cfg(test)]
    pub fn from_value(value: &Value) -> Result<Self, SchemaError> {
        let exact = ExactJson::from_serde_value(value).ok_or(SchemaError::InvalidSchema {
            path: "/".to_owned(),
            reason: SchemaSyntaxReason::SchemaMustBeObjectOrBool,
        })?;
        Self::from_exact(&exact)
    }

    fn from_exact(value: &ExactJson) -> Result<Self, SchemaError> {
        let compiled = compile_schema(value, "", 0)?;
        let raw = value.to_compact_json();
        Ok(Self { raw, compiled })
    }

    /// Compact JSON representation of the validated schema, used to instruct the model.
    pub fn compact_json(&self) -> &str {
        &self.raw
    }

    /// Validate a parsed JSON value against this schema.
    #[cfg(test)]
    pub fn validate(&self, instance: &Value) -> Result<(), SchemaError> {
        let exact =
            ExactJson::from_serde_value(instance).ok_or_else(|| SchemaError::ValidationFailed {
                violations: vec![SchemaViolation {
                    path: "/".to_owned(),
                    message: "value contains a non-finite number".to_owned(),
                }],
            })?;
        self.validate_exact(&exact)
    }

    fn validate_exact(&self, instance: &ExactJson) -> Result<(), SchemaError> {
        let mut violations = Vec::new();
        validate_node(&self.compiled, instance, "", 0, &mut violations);
        if violations.is_empty() {
            Ok(())
        } else {
            Err(SchemaError::ValidationFailed { violations })
        }
    }

    /// Parse an assistant response as JSON and validate it against this schema
    /// using exact decimal numeric comparison.
    pub fn validate_response_text(&self, text: &str) -> Result<StructuredOutput, SchemaError> {
        let trimmed = text.trim();
        let _: Value = serde_json::from_str(trimmed).map_err(SchemaError::OutputNotJson)?;
        let exact = ExactJson::parse_str(trimmed).ok_or_else(|| SchemaError::ValidationFailed {
            violations: vec![SchemaViolation {
                path: "/".to_owned(),
                message: "value contains a non-finite or unsupported number".to_owned(),
            }],
        })?;
        self.validate_exact(&exact)?;
        StructuredOutput::from_exact(&exact).map_err(SchemaError::OutputNotJson)
    }
}

/// Keywords permitted inside an object JSON Schema: supported validating
/// keywords plus standard non-validating Draft-07 / Draft 2020-12 annotations.
fn is_supported_schema_keyword(keyword: &str) -> bool {
    matches!(
        keyword,
        // Supported validating keywords
        "type"
            | "const"
            | "enum"
            | "minLength"
            | "maxLength"
            | "minimum"
            | "maximum"
            | "exclusiveMinimum"
            | "exclusiveMaximum"
            | "minItems"
            | "maxItems"
            | "items"
            | "required"
            | "properties"
            | "additionalProperties"
            | "allOf"
            | "anyOf"
            | "oneOf"
            // Standard non-validating metadata / annotation keywords
            | "$schema"
            | "$id"
            | "$comment"
            | "title"
            | "description"
            | "default"
            | "examples"
            | "readOnly"
            | "writeOnly"
            | "deprecated"
    )
}

fn compile_schema(
    value: &ExactJson,
    path: &str,
    depth: usize,
) -> Result<CompiledSchema, SchemaError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(SchemaError::NestingTooDeep {
            path: display_path(path).to_owned(),
            max_depth: MAX_SCHEMA_DEPTH,
        });
    }
    match value {
        ExactJson::Bool(flag) => Ok(CompiledSchema::Bool(*flag)),
        ExactJson::Object(map) => Ok(CompiledSchema::Object(Box::new(compile_object_schema(
            map, path, depth,
        )?))),
        _ => Err(SchemaError::InvalidSchema {
            path: display_path(path).to_owned(),
            reason: SchemaSyntaxReason::SchemaMustBeObjectOrBool,
        }),
    }
}

fn compile_object_schema(
    map: &BTreeMap<String, ExactJson>,
    path: &str,
    depth: usize,
) -> Result<ObjectSchema, SchemaError> {
    for key in map.keys() {
        if !is_supported_schema_keyword(key) {
            return Err(SchemaError::InvalidSchema {
                path: join_pointer(path, key),
                reason: SchemaSyntaxReason::UnsupportedKeyword(key.clone()),
            });
        }
    }

    let mut out = ObjectSchema::default();

    if let Some(ty) = map.get("type") {
        let ty_path = join_pointer(path, "type");
        out.types = Some(parse_type_keyword(ty, &ty_path)?);
    }
    if let Some(const_val) = map.get("const") {
        out.const_value = Some(const_val.clone());
    }
    if let Some(enum_val) = map.get("enum") {
        let Some(items) = enum_val.as_array().filter(|arr| !arr.is_empty()) else {
            return Err(SchemaError::InvalidSchema {
                path: join_pointer(path, "enum"),
                reason: SchemaSyntaxReason::EnumMustBeNonEmptyArray,
            });
        };
        out.enum_values = Some(items.to_vec());
    }

    out.min_length = parse_non_neg_int(map, "minLength", path)?;
    out.max_length = parse_non_neg_int(map, "maxLength", path)?;
    out.minimum = parse_finite_number(map, "minimum", path)?;
    out.maximum = parse_finite_number(map, "maximum", path)?;
    out.exclusive_minimum = parse_finite_number(map, "exclusiveMinimum", path)?;
    out.exclusive_maximum = parse_finite_number(map, "exclusiveMaximum", path)?;
    out.min_items = parse_non_neg_int(map, "minItems", path)?;
    out.max_items = parse_non_neg_int(map, "maxItems", path)?;

    if let Some(items_val) = map.get("items") {
        let items_path = join_pointer(path, "items");
        out.items = Some(match items_val {
            ExactJson::Array(tuple) => {
                let mut compiled = Vec::with_capacity(tuple.len());
                for (index, item) in tuple.iter().enumerate() {
                    let sub_path = join_pointer(&items_path, &index.to_string());
                    compiled.push(compile_schema(item, &sub_path, depth + 1)?);
                }
                ItemsSchema::Tuple(compiled)
            }
            other => ItemsSchema::All(Box::new(compile_schema(other, &items_path, depth + 1)?)),
        });
    }

    if let Some(req_val) = map.get("required") {
        let Some(entries) = req_val.as_array() else {
            return Err(SchemaError::InvalidSchema {
                path: join_pointer(path, "required"),
                reason: SchemaSyntaxReason::RequiredMustBeStringArray,
            });
        };
        let mut required = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(name) = entry.as_str() else {
                return Err(SchemaError::InvalidSchema {
                    path: join_pointer(path, "required"),
                    reason: SchemaSyntaxReason::RequiredMustBeStringArray,
                });
            };
            required.push(name.to_owned());
        }
        out.required = required;
    }

    if let Some(props_val) = map.get("properties") {
        let props_path = join_pointer(path, "properties");
        let Some(props_obj) = props_val.as_object() else {
            return Err(SchemaError::InvalidSchema {
                path: props_path,
                reason: SchemaSyntaxReason::PropertiesMustBeObject,
            });
        };
        for (key, sub) in props_obj {
            let sub_path = join_pointer(&props_path, key);
            out.properties
                .insert(key.clone(), compile_schema(sub, &sub_path, depth + 1)?);
        }
    }

    if let Some(add_val) = map.get("additionalProperties") {
        let add_path = join_pointer(path, "additionalProperties");
        out.additional_properties = Some(match add_val {
            ExactJson::Bool(true) => AdditionalProperties::Allow,
            ExactJson::Bool(false) => AdditionalProperties::Disallow,
            other => {
                AdditionalProperties::Schema(Box::new(compile_schema(other, &add_path, depth + 1)?))
            }
        });
    }

    out.all_of = parse_subschema_array(map, "allOf", path, depth)?;
    out.any_of = parse_subschema_array(map, "anyOf", path, depth)?;
    out.one_of = parse_subschema_array(map, "oneOf", path, depth)?;

    Ok(out)
}

fn parse_type_keyword(value: &ExactJson, path: &str) -> Result<Vec<JsonType>, SchemaError> {
    match value {
        ExactJson::String(name) => {
            let parsed = JsonType::parse(name).ok_or_else(|| SchemaError::InvalidSchema {
                path: path.to_owned(),
                reason: SchemaSyntaxReason::UnknownTypeName(name.clone()),
            })?;
            Ok(vec![parsed])
        }
        ExactJson::Array(items) if !items.is_empty() => {
            let mut types = Vec::with_capacity(items.len());
            for item in items {
                let Some(name) = item.as_str() else {
                    return Err(SchemaError::InvalidSchema {
                        path: path.to_owned(),
                        reason: SchemaSyntaxReason::InvalidTypeKeyword,
                    });
                };
                let parsed = JsonType::parse(name).ok_or_else(|| SchemaError::InvalidSchema {
                    path: path.to_owned(),
                    reason: SchemaSyntaxReason::UnknownTypeName(name.to_owned()),
                })?;
                if !types.contains(&parsed) {
                    types.push(parsed);
                }
            }
            Ok(types)
        }
        _ => Err(SchemaError::InvalidSchema {
            path: path.to_owned(),
            reason: SchemaSyntaxReason::InvalidTypeKeyword,
        }),
    }
}

fn parse_non_neg_int(
    map: &BTreeMap<String, ExactJson>,
    keyword: &'static str,
    path: &str,
) -> Result<Option<u64>, SchemaError> {
    let Some(value) = map.get(keyword) else {
        return Ok(None);
    };
    let Some(num) = value.as_number().and_then(ExactNumber::as_u64) else {
        return Err(SchemaError::InvalidSchema {
            path: join_pointer(path, keyword),
            reason: SchemaSyntaxReason::NonNegativeIntegerExpected(keyword),
        });
    };
    Ok(Some(num))
}

fn parse_finite_number(
    map: &BTreeMap<String, ExactJson>,
    keyword: &'static str,
    path: &str,
) -> Result<Option<ExactNumber>, SchemaError> {
    let Some(value) = map.get(keyword) else {
        return Ok(None);
    };
    let Some(num) = value.as_number() else {
        return Err(SchemaError::InvalidSchema {
            path: join_pointer(path, keyword),
            reason: SchemaSyntaxReason::FiniteNumberExpected(keyword),
        });
    };
    Ok(Some(num.clone()))
}

fn parse_subschema_array(
    map: &BTreeMap<String, ExactJson>,
    keyword: &'static str,
    path: &str,
    depth: usize,
) -> Result<Option<Vec<CompiledSchema>>, SchemaError> {
    let Some(value) = map.get(keyword) else {
        return Ok(None);
    };
    let kw_path = join_pointer(path, keyword);
    let Some(items) = value.as_array().filter(|arr| !arr.is_empty()) else {
        return Err(SchemaError::InvalidSchema {
            path: kw_path,
            reason: SchemaSyntaxReason::SubschemaArrayMustBeNonEmpty(keyword),
        });
    };
    let mut compiled = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let sub_path = join_pointer(&kw_path, &index.to_string());
        compiled.push(compile_schema(item, &sub_path, depth + 1)?);
    }
    Ok(Some(compiled))
}

fn push_violation(violations: &mut Vec<SchemaViolation>, path: &str, message: impl Into<String>) {
    if violations.len() < MAX_VIOLATIONS {
        violations.push(SchemaViolation {
            path: display_path(path).to_owned(),
            message: message.into(),
        });
    }
}

fn validate_node(
    schema: &CompiledSchema,
    instance: &ExactJson,
    path: &str,
    depth: usize,
    violations: &mut Vec<SchemaViolation>,
) {
    if violations.len() >= MAX_VIOLATIONS {
        return;
    }
    if depth > MAX_SCHEMA_DEPTH {
        push_violation(
            violations,
            path,
            format!("value nesting exceeds {MAX_SCHEMA_DEPTH} levels"),
        );
        return;
    }
    let obj = match schema {
        CompiledSchema::Bool(true) => return,
        CompiledSchema::Bool(false) => {
            push_violation(violations, path, "value is disallowed by schema");
            return;
        }
        CompiledSchema::Object(obj) => obj,
    };

    if let Some(types) = &obj.types
        && !types.iter().any(|ty| ty.matches(instance))
    {
        let expected = types
            .iter()
            .map(|ty| ty.label())
            .collect::<Vec<_>>()
            .join(" or ");
        push_violation(
            violations,
            path,
            format!("expected {expected}, got {}", value_type_label(instance)),
        );
    }

    if let Some(expected) = &obj.const_value
        && !json_equals(instance, expected)
    {
        push_violation(violations, path, format!("value must equal {expected}"));
    }

    if let Some(allowed) = &obj.enum_values
        && !allowed.iter().any(|item| json_equals(instance, item))
    {
        push_violation(
            violations,
            path,
            "value is not one of the allowed enum values",
        );
    }

    if let Some(text) = instance.as_str() {
        let char_len = text.chars().count() as u64;
        if let Some(min) = obj.min_length
            && char_len < min
        {
            push_violation(
                violations,
                path,
                format!("string length {char_len} is less than minLength {min}"),
            );
        }
        if let Some(max) = obj.max_length
            && char_len > max
        {
            push_violation(
                violations,
                path,
                format!("string length {char_len} exceeds maxLength {max}"),
            );
        }
    }

    if let Some(num) = instance.as_number() {
        if let Some(min) = &obj.minimum
            && num < min
        {
            push_violation(
                violations,
                path,
                format!("value {num} is less than minimum {min}"),
            );
        }
        if let Some(max) = &obj.maximum
            && num > max
        {
            push_violation(
                violations,
                path,
                format!("value {num} exceeds maximum {max}"),
            );
        }
        if let Some(min) = &obj.exclusive_minimum
            && num <= min
        {
            push_violation(
                violations,
                path,
                format!("value {num} must be strictly greater than exclusiveMinimum {min}"),
            );
        }
        if let Some(max) = &obj.exclusive_maximum
            && num >= max
        {
            push_violation(
                violations,
                path,
                format!("value {num} must be strictly less than exclusiveMaximum {max}"),
            );
        }
    }

    if let Some(array) = instance.as_array() {
        let len = array.len() as u64;
        if let Some(min) = obj.min_items
            && len < min
        {
            push_violation(
                violations,
                path,
                format!("array length {len} is less than minItems {min}"),
            );
        }
        if let Some(max) = obj.max_items
            && len > max
        {
            push_violation(
                violations,
                path,
                format!("array length {len} exceeds maxItems {max}"),
            );
        }
        if let Some(items_schema) = &obj.items {
            match items_schema {
                ItemsSchema::All(sub) => {
                    for (index, item) in array.iter().enumerate() {
                        let item_path = join_pointer(path, &index.to_string());
                        validate_node(sub, item, &item_path, depth + 1, violations);
                    }
                }
                ItemsSchema::Tuple(subs) => {
                    for (index, (item, sub)) in array.iter().zip(subs.iter()).enumerate() {
                        let item_path = join_pointer(path, &index.to_string());
                        validate_node(sub, item, &item_path, depth + 1, violations);
                    }
                }
            }
        }
    }

    if let Some(object) = instance.as_object() {
        for req in &obj.required {
            if !object.contains_key(req) {
                let req_path = join_pointer(path, req);
                push_violation(
                    violations,
                    &req_path,
                    format!("missing required property \"{req}\""),
                );
            }
        }
        for (key, prop_schema) in &obj.properties {
            if let Some(val) = object.get(key) {
                let prop_path = join_pointer(path, key);
                validate_node(prop_schema, val, &prop_path, depth + 1, violations);
            }
        }
        if let Some(additional) = &obj.additional_properties {
            for (key, val) in object {
                if obj.properties.contains_key(key) {
                    continue;
                }
                let prop_path = join_pointer(path, key);
                match additional {
                    AdditionalProperties::Allow => {}
                    AdditionalProperties::Disallow => {
                        push_violation(
                            violations,
                            &prop_path,
                            format!("additional property \"{key}\" is not allowed"),
                        );
                    }
                    AdditionalProperties::Schema(sub) => {
                        validate_node(sub, val, &prop_path, depth + 1, violations);
                    }
                }
            }
        }
    }

    if let Some(all_of) = &obj.all_of {
        for sub in all_of {
            validate_node(sub, instance, path, depth + 1, violations);
        }
    }
    if let Some(any_of) = &obj.any_of {
        let matched = any_of.iter().any(|sub| {
            let mut probe = Vec::new();
            validate_node(sub, instance, path, depth + 1, &mut probe);
            probe.is_empty()
        });
        if !matched {
            push_violation(violations, path, "value did not match any schema in anyOf");
        }
    }
    if let Some(one_of) = &obj.one_of {
        let matched = one_of
            .iter()
            .filter(|sub| {
                let mut probe = Vec::new();
                validate_node(sub, instance, path, depth + 1, &mut probe);
                probe.is_empty()
            })
            .count();
        if matched == 0 {
            push_violation(violations, path, "value did not match any schema in oneOf");
        } else if matched > 1 {
            push_violation(
                violations,
                path,
                format!("value matched {matched} schemas in oneOf, expected exactly 1"),
            );
        }
    }
}

/// Append a concise structured-output instruction when `--json-schema` is active.
pub fn augment_prompt_with_schema(text: &str, schema: &JsonSchema) -> String {
    format!(
        "{text}\n\n[Structured output requirement]\nRespond with a single valid JSON value conforming to this JSON Schema, with no surrounding prose or markdown code fences:\n{}",
        schema.compact_json()
    )
}

/// Parse one NDJSON input line. Returns `Ok(None)` for blank/whitespace-only lines.
pub fn parse_input_line(
    line: &str,
    line_number: usize,
) -> Result<Option<StreamInput>, NdjsonError> {
    if line.len() > MAX_NDJSON_LINE_BYTES {
        return Err(NdjsonError::LineTooLong {
            max_bytes: MAX_NDJSON_LINE_BYTES,
        });
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    serde_json::from_str::<StreamInput>(trimmed)
        .map(Some)
        .map_err(|source| NdjsonError::InvalidInputJson {
            line: line_number,
            source,
        })
}

/// Cancel-safe async line reader enforcing a strict per-line byte bound.
///
/// Partial bytes already consumed from `reader` live in `partial`, so dropping
/// an in-flight [`Self::next_line`] future inside `tokio::select!` never loses
/// input bytes.
pub struct BoundedLineReader<R> {
    reader: R,
    max_bytes: usize,
    partial: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> BoundedLineReader<R> {
    pub fn new(reader: R, max_bytes: usize) -> Self {
        Self {
            reader,
            max_bytes,
            partial: Vec::new(),
        }
    }

    /// Read the next line up to `max_bytes` bytes (excluding the trailing `\n` or `\r\n`).
    ///
    /// Cancel-safe: if cancelled while awaiting `fill_buf`, any bytes already
    /// read remain in `self.partial` for the next call.
    pub async fn next_line(&mut self) -> Result<Option<String>, NdjsonError> {
        loop {
            let chunk = self.reader.fill_buf().await.map_err(NdjsonError::InputIo)?;
            if chunk.is_empty() {
                if self.partial.is_empty() {
                    return Ok(None);
                }
                break;
            }
            if let Some(newline_pos) = chunk.iter().position(|&b| b == b'\n') {
                if self.partial.len().saturating_add(newline_pos) > self.max_bytes {
                    self.reader.consume(newline_pos + 1);
                    self.partial.clear();
                    return Err(NdjsonError::LineTooLong {
                        max_bytes: self.max_bytes,
                    });
                }
                self.partial.extend_from_slice(&chunk[..newline_pos]);
                self.reader.consume(newline_pos + 1);
                break;
            }
            if self.partial.len().saturating_add(chunk.len()) > self.max_bytes {
                let len = chunk.len();
                self.reader.consume(len);
                self.partial.clear();
                return Err(NdjsonError::LineTooLong {
                    max_bytes: self.max_bytes,
                });
            }
            self.partial.extend_from_slice(chunk);
            let len = chunk.len();
            self.reader.consume(len);
        }
        let mut buf = std::mem::take(&mut self.partial);
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        String::from_utf8(buf).map(Some).map_err(|error| {
            NdjsonError::InputIo(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        })
    }
}

/// Async reader fed by a dedicated detached OS thread so blocking `stdin`
/// reads never prevent Tokio runtime shutdown when a duplex caller keeps its
/// write pipe open after the CLI exits.
struct ChannelReader {
    rx: tokio::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    buffer: Vec<u8>,
    offset: usize,
}

impl ChannelReader {
    fn from_receiver(rx: tokio::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>) -> Self {
        Self {
            rx,
            buffer: Vec::new(),
            offset: 0,
        }
    }
}

impl AsyncRead for ChannelReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        loop {
            if self.offset < self.buffer.len() {
                let remaining = &self.buffer[self.offset..];
                let to_copy = remaining.len().min(buf.remaining());
                buf.put_slice(&remaining[..to_copy]);
                self.offset += to_copy;
                if self.offset >= self.buffer.len() {
                    self.buffer.clear();
                    self.offset = 0;
                }
                return Poll::Ready(Ok(()));
            }
            match self.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Err(err))) => return Poll::Ready(Err(err)),
                Poll::Ready(Some(Ok(chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.buffer = chunk;
                    self.offset = 0;
                }
            }
        }
    }
}

/// Spawn a detached OS thread that forwards raw chunks from `std::io::stdin()`
/// into an async [`ChannelReader`].
///
/// The thread is deliberately detached because a blocking `read(0)` on an open
/// pipe cannot be cancelled portably without closing fd 0. Keeping it off
/// Tokio's blocking pool guarantees `Runtime::drop` exits immediately on error
/// or completion even when the parent process keeps stdin open.
fn spawn_stdin_reader() -> std::io::Result<ChannelReader> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    // Deliberately detached: see doc comment above.
    let _detached = std::thread::Builder::new()
        .name("a206-ndjson-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        tx.blocking_send(Err(err)).ignore();
                        break;
                    }
                }
            }
        })?;
    Ok(ChannelReader::from_receiver(rx))
}

/// Gateway command interface used by the NDJSON runner (abstracted for deterministic tests).
pub(crate) trait GatewayClient: Clone + Send + Sync + 'static {
    fn call(&self, body: Command) -> impl Future<Output = Result<Reply, ClientError>> + Send;
}

impl GatewayClient for Client {
    async fn call(&self, body: Command) -> Result<Reply, ClientError> {
        Client::call(self, body).await
    }
}

/// Tracks streamed deltas, tool call transitions, and approval requests for one turn.
#[derive(Debug, Default)]
struct StreamMirror {
    earlier: BTreeSet<Id>,
    sent: BTreeMap<Id, (String, String)>,
    calls: BTreeMap<String, ToolCallState>,
    asked: BTreeSet<Id>,
    sent_text: String,
    ours: Option<Id>,
}

impl StreamMirror {
    fn after(thread: &Thread, sent_text: &str) -> Self {
        Self {
            earlier: thread.messages.iter().map(|m| m.id).collect(),
            asked: thread.approvals.iter().map(|a| a.id).collect(),
            sent_text: sent_text.to_owned(),
            ..Self::default()
        }
    }

    fn locate_user_message(&mut self, thread: &Thread) -> Option<Id> {
        if self.ours.is_none() {
            self.ours = thread
                .messages
                .iter()
                .find(|m| {
                    m.role == Role::User
                        && !self.earlier.contains(&m.id)
                        && m.text == self.sent_text
                })
                .map(|m| m.id);
        }
        self.ours
    }

    fn update(&mut self, thread: &Thread) -> Vec<StreamEventPayload> {
        let mut events = Vec::new();
        for message in &thread.messages {
            if self.earlier.contains(&message.id) || message.role != Role::Assistant {
                continue;
            }
            let (sent_text, sent_reasoning) = self.sent.entry(message.id).or_default();
            match diff_stream_text(sent_reasoning, &message.reasoning) {
                Some(TextUpdate::Delta(delta)) => {
                    events.push(StreamEventPayload::ReasoningDelta {
                        message_id: message.id,
                        delta,
                    });
                }
                Some(TextUpdate::Replace(text)) => {
                    events.push(StreamEventPayload::ReasoningReplace {
                        message_id: message.id,
                        text,
                    });
                }
                None => {}
            }
            match diff_stream_text(sent_text, &message.text) {
                Some(TextUpdate::Delta(delta)) => {
                    events.push(StreamEventPayload::TextDelta {
                        message_id: message.id,
                        delta,
                    });
                }
                Some(TextUpdate::Replace(text)) => {
                    events.push(StreamEventPayload::TextReplace {
                        message_id: message.id,
                        text,
                    });
                }
                None => {}
            }
            for call in &message.tool_calls {
                let key = format!("{}/{}", message.id, call.id);
                let prev = self.calls.insert(key, call.state);
                match prev {
                    None => {
                        events.push(StreamEventPayload::ToolCall {
                            message_id: message.id,
                            call_id: call.id.clone(),
                            tool: call.tool.clone(),
                            arguments: parse_arguments(&call.arguments),
                            digest: call.digest.clone(),
                            state: call.state,
                        });
                        if call.state.is_final() {
                            events.push(tool_result_payload(message.id, call));
                        }
                    }
                    Some(previous) if !previous.is_final() && call.state.is_final() => {
                        events.push(tool_result_payload(message.id, call));
                    }
                    Some(_) => {}
                }
            }
        }
        for approval in &thread.approvals {
            if self.asked.insert(approval.id) {
                events.push(approval_payload(approval));
            }
        }
        events
    }

    fn final_assistant_message<'a>(&self, thread: &'a Thread) -> Option<&'a a206_core::Message> {
        thread
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant && !self.earlier.contains(&m.id))
    }
}

enum TextUpdate {
    Delta(String),
    Replace(String),
}

fn diff_stream_text(sent: &mut String, now: &str) -> Option<TextUpdate> {
    if let Some(more) = now.strip_prefix(sent.as_str()) {
        if more.is_empty() {
            return None;
        }
        let more = more.to_owned();
        sent.push_str(&more);
        Some(TextUpdate::Delta(more))
    } else {
        sent.clear();
        sent.push_str(now);
        Some(TextUpdate::Replace(now.to_owned()))
    }
}

fn parse_arguments(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))
}

fn bounded_tool_output(text: Option<&str>) -> Option<String> {
    let mut text = text?.to_owned();
    if text.len() > MAX_TOOL_OUTPUT_BYTES {
        let mut end = MAX_TOOL_OUTPUT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[output shortened]");
    }
    Some(text)
}

fn tool_result_payload(message_id: Id, call: &ToolCall) -> StreamEventPayload {
    StreamEventPayload::ToolResult {
        message_id,
        call_id: call.id.clone(),
        tool: call.tool.clone(),
        state: call.state,
        output: bounded_tool_output(call.output.as_deref()),
        error: call.error.clone(),
    }
}

fn approval_payload(approval: &ApprovalRequest) -> StreamEventPayload {
    StreamEventPayload::ApprovalRequired {
        approval_id: approval.id,
        message_id: approval.message,
        call_id: approval.call.clone(),
        tool: approval.tool.clone(),
        arguments: parse_arguments(&approval.arguments),
        digest: approval.digest.clone(),
        capabilities: approval.capabilities.clone(),
    }
}

fn events_touch_thread(events: &[Event], thread: Id) -> bool {
    events.iter().any(|event| match &event.kind {
        EventKind::ThreadChanged { id } if *id == thread => true,
        EventKind::ApprovalRequested { thread: id, .. }
        | EventKind::ApprovalResolved { thread: id, .. }
        | EventKind::RunEnded { thread: id, .. }
            if *id == thread =>
        {
            true
        }
        _ => false,
    })
}

fn emit_event<W: Write>(
    writer: &mut W,
    thread_id: Id,
    payload: StreamEventPayload,
) -> Result<(), NdjsonError> {
    let line = StreamEvent::new(thread_id, payload).to_json_line()?;
    writer
        .write_all(line.as_bytes())
        .map_err(NdjsonError::OutputIo)?;
    writer.write_all(b"\n").map_err(NdjsonError::OutputIo)?;
    writer.flush().map_err(NdjsonError::OutputIo)
}

fn emit_error_if_streaming<W: Write>(
    writer: &mut W,
    output_format: OutputFormat,
    thread_id: Id,
    error: &NdjsonError,
) {
    if output_format == OutputFormat::StreamJson {
        let report = error.to_error_report();
        // Best-effort final error event on stdout; the caller returns the original error.
        emit_event(
            writer,
            thread_id,
            StreamEventPayload::Error { error: report },
        )
        .ignore();
    }
}

/// CLI options for `agent206 chat` when NDJSON or `--json-schema` mode is active.
pub struct ChatOptions {
    pub thread: Id,
    pub text: Option<String>,
    pub images: Vec<PathBuf>,
    pub input_format: InputFormat,
    pub output_format: OutputFormat,
    pub json_schema: Option<PathBuf>,
}

/// Validated upfront configuration before touching the gateway.
struct PreparedChat {
    thread: Id,
    text: Option<String>,
    input_format: InputFormat,
    output_format: OutputFormat,
    schema: Option<JsonSchema>,
}

impl PreparedChat {
    fn prepare(options: &ChatOptions) -> Result<Self, NdjsonError> {
        match options.input_format {
            InputFormat::Text => {
                if options.text.is_none() {
                    return Err(NdjsonError::InvalidArguments(
                        "TEXT is required unless --input-format stream-json is used",
                    ));
                }
            }
            InputFormat::StreamJson => {
                if options.text.is_some() {
                    return Err(NdjsonError::InvalidArguments(
                        "do not pass positional TEXT with --input-format stream-json; send user_message events on stdin",
                    ));
                }
                if !options.images.is_empty() {
                    return Err(NdjsonError::InvalidArguments(
                        "--image cannot be combined with --input-format stream-json",
                    ));
                }
                if options.output_format != OutputFormat::StreamJson {
                    return Err(NdjsonError::InvalidArguments(
                        "--input-format stream-json requires --output-format stream-json",
                    ));
                }
            }
        }
        let schema = match &options.json_schema {
            Some(path) => Some(JsonSchema::load_file(path)?),
            None => None,
        };
        Ok(Self {
            thread: options.thread,
            text: options.text.clone(),
            input_format: options.input_format,
            output_format: options.output_format,
            schema,
        })
    }
}

/// Entry point called from `crates/app/src/main.rs` for `agent206 chat` whenever
/// `--input-format stream-json`, `--output-format stream-json`, or `--json-schema` is active.
pub async fn run_chat(
    client: &Client,
    options: ChatOptions,
    stage_images: impl Future<Output = anyhow::Result<Vec<ImageAttachment>>>,
) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    let prepared = match PreparedChat::prepare(&options) {
        Ok(prepared) => prepared,
        Err(error) => {
            emit_error_if_streaming(&mut stdout, options.output_format, options.thread, &error);
            return Err(error.into());
        }
    };
    let images = if options.images.is_empty() {
        drop(stage_images);
        Vec::new()
    } else {
        match stage_images.await {
            Ok(staged) => staged,
            Err(error) => {
                if prepared.output_format == OutputFormat::StreamJson {
                    let report = ErrorReport::new(ErrorKind::InvalidRequest, format!("{error:#}"));
                    emit_event(
                        &mut stdout,
                        prepared.thread,
                        StreamEventPayload::Error { error: report },
                    )
                    .ignore();
                }
                return Err(error);
            }
        }
    };
    let result = match prepared.input_format {
        InputFormat::Text => {
            let mut empty_stdin = BoundedLineReader::new(
                tokio::io::BufReader::new(tokio::io::empty()),
                MAX_NDJSON_LINE_BYTES,
            );
            run_prepared(client, prepared, images, &mut empty_stdin, &mut stdout).await
        }
        InputFormat::StreamJson => {
            let reader = match spawn_stdin_reader() {
                Ok(reader) => reader,
                Err(err) => {
                    let error = NdjsonError::InputIo(err);
                    emit_error_if_streaming(
                        &mut stdout,
                        prepared.output_format,
                        prepared.thread,
                        &error,
                    );
                    return Err(error.into());
                }
            };
            let mut stdin =
                BoundedLineReader::new(tokio::io::BufReader::new(reader), MAX_NDJSON_LINE_BYTES);
            run_prepared(client, prepared, images, &mut stdin, &mut stdout).await
        }
    };
    if let Err(error) = result {
        return Err(error.into());
    }
    Ok(())
}

async fn run_prepared<G, R, W>(
    gateway: &G,
    prepared: PreparedChat,
    images: Vec<ImageAttachment>,
    stdin: &mut BoundedLineReader<R>,
    stdout: &mut W,
) -> Result<(), NdjsonError>
where
    G: GatewayClient,
    R: AsyncBufRead + Unpin,
    W: Write,
{
    match prepared.input_format {
        InputFormat::Text => {
            let text = match prepared.text.clone() {
                Some(text) => text,
                None => {
                    let error = NdjsonError::InvalidArguments(
                        "TEXT is required unless --input-format stream-json is used",
                    );
                    emit_error_if_streaming(
                        stdout,
                        prepared.output_format,
                        prepared.thread,
                        &error,
                    );
                    return Err(error);
                }
            };
            let result = run_single_turn_session(gateway, &prepared, text, images, stdout).await;
            if let Err(error) = &result {
                emit_error_if_streaming(stdout, prepared.output_format, prepared.thread, error);
            }
            result
        }
        InputFormat::StreamJson => {
            match run_stream_input_session(gateway, &prepared, stdin, stdout).await {
                Ok(None) => Ok(()),
                // Deferred control/queue errors were already emitted to stdout when they occurred.
                Ok(Some(deferred)) => Err(deferred),
                Err(error) => {
                    emit_error_if_streaming(
                        stdout,
                        prepared.output_format,
                        prepared.thread,
                        &error,
                    );
                    Err(error)
                }
            }
        }
    }
}

async fn fetch_thread<G: GatewayClient>(
    gateway: &G,
    thread_id: Id,
) -> Result<(u64, Thread), NdjsonError> {
    match gateway.call(Command::Snapshot).await? {
        Reply::Snapshot(snapshot) => {
            let thread = snapshot
                .threads
                .into_iter()
                .find(|t| t.id == thread_id)
                .ok_or(NdjsonError::ThreadNotFound(thread_id))?;
            Ok((snapshot.last_event, thread))
        }
        Reply::Error(report) => Err(NdjsonError::GatewayReply(report)),
        _ => Err(NdjsonError::UnexpectedReply {
            expected: "snapshot",
        }),
    }
}

async fn run_single_turn_session<G, W>(
    gateway: &G,
    prepared: &PreparedChat,
    text: String,
    images: Vec<ImageAttachment>,
    stdout: &mut W,
) -> Result<(), NdjsonError>
where
    G: GatewayClient,
    W: Write,
{
    let (cursor, thread) = fetch_thread(gateway, prepared.thread).await?;
    if prepared.output_format == OutputFormat::StreamJson {
        emit_event(
            stdout,
            prepared.thread,
            StreamEventPayload::SessionInit {
                title: thread.title.clone(),
                mode: thread.mode,
                backend: thread.backend,
                json_schema: prepared.schema.as_ref().map(|_| true),
            },
        )?;
    }
    let mut empty_stdin = BoundedLineReader::new(
        tokio::io::BufReader::new(tokio::io::empty()),
        MAX_NDJSON_LINE_BYTES,
    );
    let mut line_number = 0usize;
    let mut pending_messages = VecDeque::new();
    let mut stdin_eof = true;
    let mut session_error = None;
    execute_turn(
        gateway,
        prepared,
        1,
        text,
        images,
        cursor,
        &thread,
        &mut empty_stdin,
        &mut line_number,
        &mut pending_messages,
        &mut stdin_eof,
        &mut session_error,
        stdout,
        false,
    )
    .await?;
    Ok(())
}

async fn run_stream_input_session<G, R, W>(
    gateway: &G,
    prepared: &PreparedChat,
    stdin: &mut BoundedLineReader<R>,
    stdout: &mut W,
) -> Result<Option<NdjsonError>, NdjsonError>
where
    G: GatewayClient,
    R: AsyncBufRead + Unpin,
    W: Write,
{
    let (mut cursor, mut current_thread) = fetch_thread(gateway, prepared.thread).await?;
    if prepared.output_format == OutputFormat::StreamJson {
        emit_event(
            stdout,
            prepared.thread,
            StreamEventPayload::SessionInit {
                title: current_thread.title.clone(),
                mode: current_thread.mode,
                backend: current_thread.backend,
                json_schema: prepared.schema.as_ref().map(|_| true),
            },
        )?;
    }

    let mut turn_number: u64 = 0;
    let mut line_number: usize = 0;
    let mut pending_messages: VecDeque<String> = VecDeque::new();
    let mut stdin_eof = false;
    let mut session_error: Option<NdjsonError> = None;

    loop {
        let next_input = if let Some(text) = pending_messages.pop_front() {
            Some(StreamInput::UserMessage { text })
        } else if stdin_eof {
            None
        } else {
            read_next_input(stdin, &mut line_number).await?
        };
        let Some(input) = next_input else {
            break;
        };
        match input {
            StreamInput::UserMessage { text } => {
                turn_number += 1;
                let (next_cursor, updated_thread) = execute_turn(
                    gateway,
                    prepared,
                    turn_number,
                    text,
                    Vec::new(),
                    cursor,
                    &current_thread,
                    stdin,
                    &mut line_number,
                    &mut pending_messages,
                    &mut stdin_eof,
                    &mut session_error,
                    stdout,
                    true,
                )
                .await?;
                cursor = next_cursor;
                current_thread = updated_thread;
            }
            StreamInput::Steer { text } => {
                if let Err(error) = send_control_command(
                    gateway,
                    prepared.thread,
                    Command::Steer {
                        thread: prepared.thread,
                        text,
                    },
                )
                .await
                {
                    record_session_error(
                        stdout,
                        prepared.thread,
                        prepared.output_format,
                        &mut session_error,
                        error,
                    )?;
                }
            }
            StreamInput::Cancel => {
                if let Err(error) = send_control_command(
                    gateway,
                    prepared.thread,
                    Command::CancelRun {
                        thread: prepared.thread,
                    },
                )
                .await
                {
                    record_session_error(
                        stdout,
                        prepared.thread,
                        prepared.output_format,
                        &mut session_error,
                        error,
                    )?;
                }
            }
        }
    }
    Ok(session_error)
}

async fn read_next_input<R: AsyncBufRead + Unpin>(
    stdin: &mut BoundedLineReader<R>,
    line_number: &mut usize,
) -> Result<Option<StreamInput>, NdjsonError> {
    loop {
        let Some(raw) = stdin.next_line().await? else {
            return Ok(None);
        };
        *line_number += 1;
        if let Some(parsed) = parse_input_line(&raw, *line_number)? {
            return Ok(Some(parsed));
        }
    }
}

fn record_session_error<W: Write>(
    stdout: &mut W,
    thread_id: Id,
    output_format: OutputFormat,
    session_error: &mut Option<NdjsonError>,
    error: NdjsonError,
) -> Result<(), NdjsonError> {
    if output_format == OutputFormat::StreamJson {
        emit_event(
            stdout,
            thread_id,
            StreamEventPayload::Error {
                error: error.to_error_report(),
            },
        )?;
    }
    if session_error.is_none() {
        *session_error = Some(error);
    }
    Ok(())
}

async fn send_control_command<G: GatewayClient>(
    gateway: &G,
    thread_id: Id,
    command: Command,
) -> Result<(), NdjsonError> {
    match gateway.call(command).await {
        Ok(Reply::Error(report)) => {
            tracing::warn!(
                thread = %thread_id,
                error = &report as &dyn std::error::Error,
                "gateway rejected control command"
            );
            Err(NdjsonError::GatewayReply(report))
        }
        Ok(_) => Ok(()),
        Err(error) => {
            let report = a206_runtime::error::report(&error);
            tracing::warn!(
                thread = %thread_id,
                error = &report as &dyn std::error::Error,
                "control command failed"
            );
            Err(NdjsonError::Gateway(error))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn try_cancel_admitted_run<G: GatewayClient, W: Write>(
    gateway: &G,
    thread_id: Id,
    output_format: OutputFormat,
    cursor: &mut u64,
    mirror: &mut StreamMirror,
    cancel_sent: &mut bool,
    record_error: bool,
    session_error: &mut Option<NdjsonError>,
    stdout: &mut W,
) -> Result<(), NdjsonError> {
    if *cancel_sent {
        return Ok(());
    }
    if mirror.ours.is_none()
        && let Ok((snap_cursor, snapshot_thread)) = fetch_thread(gateway, thread_id).await
    {
        *cursor = snap_cursor;
        mirror.locate_user_message(&snapshot_thread);
        if output_format == OutputFormat::StreamJson {
            for payload in mirror.update(&snapshot_thread) {
                emit_event(stdout, thread_id, payload)?;
            }
        }
    }
    let Some(message) = mirror.ours else {
        // Our Command::Send has not been confirmed admitted yet; never fall
        // back to a thread-wide CancelRun that could stop an unrelated run.
        return Ok(());
    };
    *cancel_sent = true;
    if let Err(error) = send_control_command(
        gateway,
        thread_id,
        Command::CancelRunOf {
            thread: thread_id,
            message,
        },
    )
    .await
        && record_error
    {
        record_session_error(stdout, thread_id, output_format, session_error, error)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_turn<G, R, W>(
    gateway: &G,
    prepared: &PreparedChat,
    turn_number: u64,
    raw_text: String,
    images: Vec<ImageAttachment>,
    mut cursor: u64,
    before_thread: &Thread,
    stdin: &mut BoundedLineReader<R>,
    line_number: &mut usize,
    pending_messages: &mut VecDeque<String>,
    stdin_eof: &mut bool,
    session_error: &mut Option<NdjsonError>,
    stdout: &mut W,
    allow_stdin_control: bool,
) -> Result<(u64, Thread), NdjsonError>
where
    G: GatewayClient,
    R: AsyncBufRead + Unpin,
    W: Write,
{
    let sent_text = match &prepared.schema {
        Some(schema) => augment_prompt_with_schema(&raw_text, schema),
        None => raw_text,
    };
    let mut mirror = StreamMirror::after(before_thread, &sent_text);

    if prepared.output_format == OutputFormat::StreamJson {
        emit_event(
            stdout,
            prepared.thread,
            StreamEventPayload::TurnStart {
                turn: turn_number,
                message_id: None,
            },
        )?;
    }

    let send_gateway = gateway.clone();
    let thread_id = prepared.thread;
    let outgoing_text = sent_text.clone();
    let mut sending = tokio::spawn(async move {
        send_gateway
            .call(Command::Send {
                thread: thread_id,
                text: outgoing_text,
                attachments: Vec::new(),
                images,
            })
            .await
    });

    let mut cancel_requested = false;
    let mut cancel_from_input_error = false;
    let mut cancel_sent = false;
    let mut deferred_input_error: Option<NdjsonError> = None;

    let reply = loop {
        let can_read_stdin = allow_stdin_control && !*stdin_eof && deferred_input_error.is_none();
        let pending_cancel = cancel_requested && !cancel_sent;
        let should_poll = prepared.output_format == OutputFormat::StreamJson || pending_cancel;
        let poll_interval = if pending_cancel {
            CANCEL_POLL_INTERVAL
        } else {
            POLL_INTERVAL
        };
        tokio::select! {
            result = &mut sending => {
                break result??;
            }
            () = tokio::time::sleep(poll_interval), if should_poll => {
                let changed = if pending_cancel {
                    true
                } else {
                    match gateway.call(Command::Events { after: cursor }).await {
                        Ok(Reply::Events(events)) => {
                            if let Some(last) = events.last() {
                                cursor = last.sequence;
                            }
                            events_touch_thread(&events, thread_id)
                        }
                        // Fallen behind journal or transient poll issue: refresh from snapshot.
                        _ => true,
                    }
                };
                if changed && let Ok((snap_cursor, snapshot_thread)) = fetch_thread(gateway, thread_id).await {
                    cursor = snap_cursor;
                    mirror.locate_user_message(&snapshot_thread);
                    if prepared.output_format == OutputFormat::StreamJson {
                        for payload in mirror.update(&snapshot_thread) {
                            emit_event(stdout, thread_id, payload)?;
                        }
                    }
                }
                if pending_cancel {
                    try_cancel_admitted_run(
                        gateway,
                        thread_id,
                        prepared.output_format,
                        &mut cursor,
                        &mut mirror,
                        &mut cancel_sent,
                        !cancel_from_input_error,
                        session_error,
                        stdout,
                    )
                    .await?;
                }
            }
            input_res = read_next_input(stdin, line_number), if can_read_stdin => {
                match input_res {
                    Ok(None) => {
                        *stdin_eof = true;
                    }
                    Ok(Some(StreamInput::UserMessage { text })) => {
                        if pending_messages.len() < MAX_QUEUED_USER_MESSAGES {
                            pending_messages.push_back(text);
                        } else {
                            record_session_error(
                                stdout,
                                thread_id,
                                prepared.output_format,
                                session_error,
                                NdjsonError::InputQueueFull {
                                    max_queued: MAX_QUEUED_USER_MESSAGES,
                                },
                            )?;
                        }
                    }
                    Ok(Some(StreamInput::Steer { text })) => {
                        if let Err(error) = send_control_command(
                            gateway,
                            thread_id,
                            Command::Steer { thread: thread_id, text },
                        )
                        .await
                        {
                            record_session_error(
                                stdout,
                                thread_id,
                                prepared.output_format,
                                session_error,
                                error,
                            )?;
                        }
                    }
                    Ok(Some(StreamInput::Cancel)) => {
                        cancel_requested = true;
                        cancel_from_input_error = false;
                        try_cancel_admitted_run(
                            gateway,
                            thread_id,
                            prepared.output_format,
                            &mut cursor,
                            &mut mirror,
                            &mut cancel_sent,
                            true,
                            session_error,
                            stdout,
                        )
                        .await?;
                    }
                    Err(error) => {
                        deferred_input_error = Some(error);
                        if !cancel_requested {
                            cancel_requested = true;
                            cancel_from_input_error = true;
                        }
                        try_cancel_admitted_run(
                            gateway,
                            thread_id,
                            prepared.output_format,
                            &mut cursor,
                            &mut mirror,
                            &mut cancel_sent,
                            false,
                            session_error,
                            stdout,
                        )
                        .await?;
                    }
                }
            }
        }
    };

    if let Some(input_error) = deferred_input_error {
        return Err(input_error);
    }

    let mut final_thread = match reply {
        Reply::Thread(thread) => *thread,
        Reply::Error(report) => return Err(NdjsonError::GatewayReply(report)),
        _ => return Err(NdjsonError::UnexpectedReply { expected: "thread" }),
    };

    if prepared.output_format == OutputFormat::StreamJson {
        for payload in mirror.update(&final_thread) {
            emit_event(stdout, thread_id, payload)?;
        }
    }

    // GW-009: RunState::Cancelling is still active until the run settles (e.g.
    // to Cancelled); keep polling instead of emitting a premature terminal
    // event or failing on an in-flight state.
    while final_thread.state == RunState::Cancelling {
        tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
        let (snap_cursor, snapshot_thread) = fetch_thread(gateway, thread_id).await?;
        cursor = snap_cursor;
        if prepared.output_format == OutputFormat::StreamJson {
            for payload in mirror.update(&snapshot_thread) {
                emit_event(stdout, thread_id, payload)?;
            }
        }
        final_thread = snapshot_thread;
    }

    let final_assistant = mirror.final_assistant_message(&final_thread);
    let final_text = final_assistant.map(|m| m.text.clone()).unwrap_or_default();
    let final_message_id = final_assistant.map(|m| m.id);

    match final_thread.state {
        RunState::Complete => {
            let structured_output = match &prepared.schema {
                Some(schema) => Some(schema.validate_response_text(&final_text)?),
                None => None,
            };
            match prepared.output_format {
                OutputFormat::StreamJson => {
                    emit_event(
                        stdout,
                        thread_id,
                        StreamEventPayload::TurnComplete {
                            turn: turn_number,
                            state: RunState::Complete,
                            message_id: final_message_id,
                            text: final_text,
                            usage: final_thread.run_usage.clone(),
                            structured_output,
                        },
                    )?;
                }
                OutputFormat::Text => {
                    let formatted =
                        toml::to_string_pretty(&Reply::Thread(Box::new(final_thread.clone())))
                            .map_err(NdjsonError::TomlFormat)?;
                    stdout
                        .write_all(formatted.as_bytes())
                        .map_err(NdjsonError::OutputIo)?;
                    stdout.write_all(b"\n").map_err(NdjsonError::OutputIo)?;
                    stdout.flush().map_err(NdjsonError::OutputIo)?;
                }
            }
            Ok((cursor, final_thread))
        }
        RunState::Cancelled => {
            if prepared.output_format == OutputFormat::StreamJson {
                emit_event(
                    stdout,
                    thread_id,
                    StreamEventPayload::TurnComplete {
                        turn: turn_number,
                        state: RunState::Cancelled,
                        message_id: final_message_id,
                        text: final_text,
                        usage: final_thread.run_usage.clone(),
                        structured_output: None,
                    },
                )?;
            }
            if allow_stdin_control {
                Ok((cursor, final_thread))
            } else {
                Err(NdjsonError::RunCancelled)
            }
        }
        RunState::Failed | RunState::Idle | RunState::Running | RunState::Cancelling => {
            let report = final_thread.error.clone().unwrap_or_else(|| {
                ErrorReport::new(
                    ErrorKind::Other,
                    format!("turn ended in unexpected state {:?}", final_thread.state),
                )
            });
            Err(NdjsonError::RunFailed(report))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Message, Settings, Snapshot};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    // INT-019: NDJSON input parsing tests.
    #[test]
    fn int_019_ndjson_input_parses_user_message_steer_cancel_and_blank_lines() {
        let msg = parse_input_line(r#"{"type":"user_message","text":"hello world"}"#, 1)
            .unwrap()
            .unwrap();
        assert_eq!(
            msg,
            StreamInput::UserMessage {
                text: "hello world".into()
            }
        );

        let steer = parse_input_line(r#"  {"type": "steer", "text": "focus on tests"}  "#, 2)
            .unwrap()
            .unwrap();
        assert_eq!(
            steer,
            StreamInput::Steer {
                text: "focus on tests".into()
            }
        );

        let cancel = parse_input_line(r#"{"type":"cancel"}"#, 3)
            .unwrap()
            .unwrap();
        assert_eq!(cancel, StreamInput::Cancel);

        assert_eq!(parse_input_line("", 4).unwrap(), None);
        assert_eq!(parse_input_line("   \t\r  ", 5).unwrap(), None);
    }

    #[test]
    fn int_019_ndjson_input_rejects_malformed_and_oversized_lines() {
        let malformed = parse_input_line("{not valid json", 7).unwrap_err();
        assert!(matches!(
            malformed,
            NdjsonError::InvalidInputJson { line: 7, .. }
        ));
        assert_eq!(malformed.to_error_report().kind, ErrorKind::InvalidRequest);

        let unknown_type = parse_input_line(r#"{"type":"approve_all"}"#, 8).unwrap_err();
        assert!(matches!(
            unknown_type,
            NdjsonError::InvalidInputJson { line: 8, .. }
        ));

        let oversized_text = "a".repeat(MAX_NDJSON_LINE_BYTES + 1);
        let oversized = parse_input_line(&oversized_text, 9).unwrap_err();
        assert!(matches!(
            oversized,
            NdjsonError::LineTooLong {
                max_bytes: MAX_NDJSON_LINE_BYTES
            }
        ));
    }

    #[tokio::test]
    async fn int_019_bounded_line_reader_rejects_oversized_lines_without_unbounded_read() {
        let mut big = vec![b'x'; 256];
        big.push(b'\n');
        let mut reader = BoundedLineReader::new(tokio::io::BufReader::new(big.as_slice()), 128);
        let err = reader.next_line().await.unwrap_err();
        assert!(matches!(err, NdjsonError::LineTooLong { max_bytes: 128 }));

        let valid = b"{\"type\":\"cancel\"}\r\n{\"type\":\"user_message\",\"text\":\"hi\"}\n";
        let mut reader = BoundedLineReader::new(tokio::io::BufReader::new(valid.as_slice()), 128);
        assert_eq!(
            reader.next_line().await.unwrap().as_deref(),
            Some(r#"{"type":"cancel"}"#)
        );
        assert_eq!(
            reader.next_line().await.unwrap().as_deref(),
            Some(r#"{"type":"user_message","text":"hi"}"#)
        );
        assert_eq!(reader.next_line().await.unwrap(), None);
    }

    // INT-019: NDJSON output serialization tests for every event variant.
    #[test]
    fn int_019_ndjson_output_serializes_every_event_as_single_line_json() {
        let thread_id = Id::new_v4();
        let message_id = Id::new_v4();
        let approval_id = Id::new_v4();
        let corr_id = Id::new_v4();
        let report = ErrorReport::new(ErrorKind::PermissionDenied, "line1\nline2\r\nline3")
            .caused_by(ErrorReport::new(ErrorKind::InvalidRequest, "inner\ncause"))
            .with_correlation(corr_id);

        let variants: Vec<(&str, StreamEventPayload)> = vec![
            (
                "session_init",
                StreamEventPayload::SessionInit {
                    title: "Headless\nSession".into(),
                    mode: Mode::Code,
                    backend: CodingBackend::Native,
                    json_schema: Some(true),
                },
            ),
            (
                "turn_start",
                StreamEventPayload::TurnStart {
                    turn: 1,
                    message_id: Some(message_id),
                },
            ),
            (
                "text_delta",
                StreamEventPayload::TextDelta {
                    message_id,
                    delta: "hello\nworld".into(),
                },
            ),
            (
                "text_replace",
                StreamEventPayload::TextReplace {
                    message_id,
                    text: "corrected\nworld".into(),
                },
            ),
            (
                "reasoning_delta",
                StreamEventPayload::ReasoningDelta {
                    message_id,
                    delta: "step 1\nstep 2".into(),
                },
            ),
            (
                "reasoning_replace",
                StreamEventPayload::ReasoningReplace {
                    message_id,
                    text: "revised step 1\nstep 2".into(),
                },
            ),
            (
                "tool_call",
                StreamEventPayload::ToolCall {
                    message_id,
                    call_id: format!("call-{}", Id::new_v4()),
                    tool: "read_file".into(),
                    arguments: json!({"path": "a\nb"}),
                    digest: format!("sha256:{}", Id::new_v4().simple()),
                    state: ToolCallState::Running,
                },
            ),
            (
                "tool_result",
                StreamEventPayload::ToolResult {
                    message_id,
                    call_id: format!("call-{}", Id::new_v4()),
                    tool: "read_file".into(),
                    state: ToolCallState::Succeeded,
                    output: Some("first line\nsecond line".into()),
                    error: None,
                },
            ),
            (
                "approval_required",
                StreamEventPayload::ApprovalRequired {
                    approval_id,
                    message_id,
                    call_id: format!("call-{}", Id::new_v4()),
                    tool: "write_file".into(),
                    arguments: json!({"path": "out.txt"}),
                    digest: format!("sha256:{}", Id::new_v4().simple()),
                    capabilities: [Capability::WriteWorkspace].into_iter().collect(),
                },
            ),
            (
                "turn_complete",
                StreamEventPayload::TurnComplete {
                    turn: 1,
                    state: RunState::Complete,
                    message_id: Some(message_id),
                    text: "{\"ok\":true}\n".into(),
                    usage: Some(Usage {
                        input_tokens: Some(12),
                        output_tokens: Some(4),
                        cost: None,
                    }),
                    structured_output: Some(
                        StructuredOutput::from_exact(
                            &ExactJson::parse_str(r#"{"ok": true}"#).unwrap(),
                        )
                        .unwrap(),
                    ),
                },
            ),
            (
                "error",
                StreamEventPayload::Error {
                    error: report.clone(),
                },
            ),
        ];

        for (expected_type, payload) in variants {
            let event = StreamEvent::new(thread_id, payload);
            let line = event.to_json_line().unwrap();
            assert!(
                !line.contains('\n'),
                "unescaped LF in {expected_type}: {line}"
            );
            assert!(
                !line.contains('\r'),
                "unescaped CR in {expected_type}: {line}"
            );

            let parsed: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(parsed["schema_version"], json!(STREAM_SCHEMA_VERSION));
            assert_eq!(parsed["thread_id"], json!(thread_id.to_string()));
            assert_eq!(parsed["type"], json!(expected_type));

            if expected_type == "error" {
                let decoded_report: ErrorReport =
                    serde_json::from_value(parsed["error"].clone()).unwrap();
                assert_eq!(decoded_report, report);
                assert_eq!(decoded_report.correlation, Some(corr_id));
                assert_eq!(decoded_report.causes().count(), 1);
            }
        }
    }

    // INT-019: JSON Schema Draft-07 / 2020-12 subset validator tests.
    #[test]
    fn int_019_schema_validates_types_required_properties_additional_and_nested_paths() {
        let schema = JsonSchema::from_value(&json!({
            "type": "object",
            "required": ["user", "tags"],
            "additionalProperties": false,
            "properties": {
                "user": {
                    "type": "object",
                    "required": ["name", "age"],
                    "additionalProperties": false,
                    "properties": {
                        "name": { "type": "string", "minLength": 2, "maxLength": 10 },
                        "age": { "type": "integer", "minimum": 0, "maximum": 150 },
                        "nickname": { "type": ["string", "null"] }
                    }
                },
                "tags": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 3,
                    "items": { "type": "string", "minLength": 1 }
                }
            }
        }))
        .unwrap();

        assert!(
            schema
                .validate(&json!({
                    "user": { "name": "Ada", "age": 36, "nickname": null },
                    "tags": ["math"]
                }))
                .is_ok()
        );
        // Unicode scalar length check: "éé" is 2 chars (4 UTF-8 bytes).
        assert!(
            schema
                .validate(&json!({
                    "user": { "name": "éé", "age": 1.0 },
                    "tags": ["ok"]
                }))
                .is_ok()
        );

        let err = schema
            .validate(&json!({
                "user": { "name": "A", "age": 3.5, "extra_nested": true },
                "tags": ["valid", ""],
                "extra_root": 1
            }))
            .unwrap_err();
        let SchemaError::ValidationFailed { violations } = err else {
            panic!("expected ValidationFailed, got {err:?}");
        };
        let paths: BTreeSet<&str> = violations.iter().map(|v| v.path.as_str()).collect();
        assert!(paths.contains("/user/name"), "paths: {paths:?}");
        assert!(paths.contains("/user/age"), "paths: {paths:?}");
        assert!(paths.contains("/user/extra_nested"), "paths: {paths:?}");
        assert!(paths.contains("/tags/1"), "paths: {paths:?}");
        assert!(paths.contains("/extra_root"), "paths: {paths:?}");
    }

    #[test]
    fn int_019_schema_validates_enum_const_bounds_and_combinators() {
        let schema = JsonSchema::from_value(&json!({
            "type": "object",
            "required": ["version", "status", "score", "choice", "exact_one", "combined"],
            "properties": {
                "version": { "const": 1 },
                "status": { "enum": ["ok", "warn", "fail"] },
                "score": { "type": "number", "minimum": 0.5, "maximum": 10.0 },
                "choice": {
                    "anyOf": [
                        { "type": "string", "minLength": 3 },
                        { "type": "integer", "minimum": 10 }
                    ]
                },
                "exact_one": {
                    "oneOf": [
                        { "type": "integer", "maximum": 5 },
                        { "type": "integer", "minimum": 3 }
                    ]
                },
                "combined": {
                    "allOf": [
                        { "type": "object", "required": ["a"] },
                        { "type": "object", "required": ["b"] }
                    ]
                }
            }
        }))
        .unwrap();

        assert!(
            schema
                .validate(&json!({
                    "version": 1.0,
                    "status": "ok",
                    "score": 5.5,
                    "choice": "abc",
                    "exact_one": 2,
                    "combined": { "a": 1, "b": 2 }
                }))
                .is_ok()
        );

        let err = schema
            .validate(&json!({
                "version": 2,
                "status": "unknown",
                "score": 0.1,
                "choice": 5,
                "exact_one": 4,
                "combined": { "a": 1 }
            }))
            .unwrap_err();
        let SchemaError::ValidationFailed { violations } = err else {
            panic!("expected ValidationFailed");
        };
        let paths: BTreeSet<&str> = violations.iter().map(|v| v.path.as_str()).collect();
        assert!(paths.contains("/version"));
        assert!(paths.contains("/status"));
        assert!(paths.contains("/score"));
        assert!(paths.contains("/choice"));
        assert!(paths.contains("/exact_one"));
        assert!(paths.contains("/combined/b"));
    }

    #[test]
    fn int_019_schema_rejects_invalid_schema_syntax_and_oversized_files() {
        assert!(matches!(
            JsonSchema::from_value(&json!(42)),
            Err(SchemaError::InvalidSchema {
                reason: SchemaSyntaxReason::SchemaMustBeObjectOrBool,
                ..
            })
        ));
        assert!(matches!(
            JsonSchema::from_value(&json!({ "type": "not_a_type" })),
            Err(SchemaError::InvalidSchema {
                reason: SchemaSyntaxReason::UnknownTypeName(_),
                ..
            })
        ));
        assert!(matches!(
            JsonSchema::from_value(&json!({ "required": [123] })),
            Err(SchemaError::InvalidSchema {
                reason: SchemaSyntaxReason::RequiredMustBeStringArray,
                ..
            })
        ));
        assert!(matches!(
            JsonSchema::from_value(&json!({ "enum": [] })),
            Err(SchemaError::InvalidSchema {
                reason: SchemaSyntaxReason::EnumMustBeNonEmptyArray,
                ..
            })
        ));
        assert!(matches!(
            JsonSchema::from_value(&json!({ "minLength": -1 })),
            Err(SchemaError::InvalidSchema {
                reason: SchemaSyntaxReason::NonNegativeIntegerExpected("minLength"),
                ..
            })
        ));
        assert!(matches!(
            JsonSchema::from_value(&json!({ "oneOf": [] })),
            Err(SchemaError::InvalidSchema {
                reason: SchemaSyntaxReason::SubschemaArrayMustBeNonEmpty("oneOf"),
                ..
            })
        ));

        let dir = tempfile::tempdir().unwrap();
        let oversized = dir.path().join("big.schema.json");
        std::fs::write(&oversized, " ".repeat(MAX_SCHEMA_BYTES + 1)).unwrap();
        assert!(matches!(
            JsonSchema::load_file(&oversized),
            Err(SchemaError::FileTooLarge {
                max_bytes: MAX_SCHEMA_BYTES,
                ..
            })
        ));
    }

    // INT-019: End-to-end headless NDJSON session & schema validation against a scripted gateway.
    #[derive(Clone)]
    struct MockGateway {
        thread: Arc<Mutex<Thread>>,
        reply_text: Arc<Mutex<String>>,
        commands: Arc<Mutex<Vec<Command>>>,
    }

    impl MockGateway {
        fn new(reply_text: &str) -> Self {
            let thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
            Self {
                thread: Arc::new(Mutex::new(thread)),
                reply_text: Arc::new(Mutex::new(reply_text.to_owned())),
                commands: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn thread_id(&self) -> Id {
            self.thread.lock().unwrap().id
        }
    }

    impl GatewayClient for MockGateway {
        async fn call(&self, body: Command) -> Result<Reply, ClientError> {
            self.commands.lock().unwrap().push(body.clone());
            match body {
                Command::Snapshot => {
                    let thread = self.thread.lock().unwrap().clone();
                    Ok(Reply::Snapshot(Box::new(Snapshot {
                        settings: Settings::default(),
                        threads: vec![thread],
                        projects: vec![],
                        catalogs: vec![],
                        downloads: vec![],
                        plugins: vec![],
                        messengers: vec![],
                        last_event: 1,
                        managed_joshua_provider: None,
                        joshua_instances: vec![],
                        mcp_servers: vec![],
                        jobs: vec![],
                        extension_proposals: vec![],
                        goals: vec![],
                        work_items: vec![],
                        staffing: vec![],
                    })))
                }
                Command::Events { .. } => Ok(Reply::Events(vec![])),
                Command::Send { text, .. } => {
                    let mut thread = self.thread.lock().unwrap();
                    thread
                        .messages
                        .push(Message::new(Role::User, text, 1, CodingBackend::Native));
                    let mut assistant = Message::new(
                        Role::Assistant,
                        self.reply_text.lock().unwrap().clone(),
                        2,
                        CodingBackend::Native,
                    );
                    assistant.reasoning = "checking schema".into();
                    let call_id = format!("call-{}", Id::new_v4());
                    let tool_call: ToolCall = serde_json::from_value(json!({
                        "id": call_id,
                        "tool": "read_file",
                        "arguments": "{\"path\":\"Cargo.toml\"}",
                        "digest": format!("sha256:{}", Id::new_v4().simple()),
                        "state": "succeeded",
                        "output": "ok"
                    }))
                    .unwrap();
                    assistant.tool_calls.push(tool_call);
                    thread.messages.push(assistant);
                    thread.state = RunState::Complete;
                    Ok(Reply::Thread(Box::new(thread.clone())))
                }
                Command::Steer { .. } | Command::CancelRun { .. } | Command::CancelRunOf { .. } => {
                    Ok(Reply::Ok)
                }
                _ => Ok(Reply::Ok),
            }
        }
    }

    #[tokio::test]
    async fn int_019_stream_json_emits_lifecycle_events_and_validates_schema() {
        let gateway = MockGateway::new(r#"{"answer":"ok","count":2}"#);
        let schema = JsonSchema::from_value(&json!({
            "type": "object",
            "required": ["answer", "count"],
            "additionalProperties": false,
            "properties": {
                "answer": { "type": "string" },
                "count": { "type": "integer", "minimum": 1 }
            }
        }))
        .unwrap();
        let prepared = PreparedChat {
            thread: gateway.thread_id(),
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: Some(schema),
        };
        let input_bytes = b"{\"type\":\"user_message\",\"text\":\"compute\"}\n";
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(input_bytes.as_slice()),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap();

        let lines: Vec<Value> = String::from_utf8(stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let types: Vec<&str> = lines.iter().map(|v| v["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            vec![
                "session_init",
                "turn_start",
                "reasoning_delta",
                "text_delta",
                "tool_call",
                "tool_result",
                "turn_complete"
            ]
        );
        assert_eq!(
            lines.last().unwrap()["structured_output"],
            json!({"answer": "ok", "count": 2})
        );
    }

    #[tokio::test]
    async fn int_019_schema_mismatch_emits_error_event_and_fails_nonzero() {
        let gateway = MockGateway::new(r#"{"answer":"ok","count":"wrong"}"#);
        let schema = JsonSchema::from_value(&json!({
            "type": "object",
            "required": ["answer", "count"],
            "properties": {
                "answer": { "type": "string" },
                "count": { "type": "integer" }
            }
        }))
        .unwrap();
        let prepared = PreparedChat {
            thread: gateway.thread_id(),
            text: Some("compute".into()),
            input_format: InputFormat::Text,
            output_format: OutputFormat::StreamJson,
            schema: Some(schema),
        };
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(tokio::io::empty()),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        let err = run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            NdjsonError::Schema(SchemaError::ValidationFailed { .. })
        ));

        let lines: Vec<Value> = String::from_utf8(stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(
            !lines.iter().any(|v| v["type"] == "turn_complete"),
            "must never emit turn_complete on schema validation failure"
        );
        assert_eq!(
            lines.iter().filter(|v| v["type"] == "error").count(),
            1,
            "error event must be emitted exactly once"
        );
        let last = lines.last().unwrap();
        assert_eq!(last["type"], "error");
        assert_eq!(last["error"]["kind"], "InvalidRequest");
        assert!(
            last["error"]["message"]
                .as_str()
                .unwrap()
                .contains("/count")
        );
    }

    #[test]
    fn int_019_mirror_emits_approval_required_once_and_incremental_deltas() {
        let mut thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        let mut mirror = StreamMirror::after(&thread, "go");

        let mut msg = Message::new(Role::Assistant, "hel".into(), 1, CodingBackend::Native);
        msg.reasoning = "think ".into();
        let call_id = format!("call-{}", Id::new_v4());
        let digest = format!("sha256:{}", Id::new_v4().simple());
        let approval_id = Id::new_v4();
        thread.messages.push(msg.clone());
        thread.approvals.push(ApprovalRequest {
            id: approval_id,
            message: msg.id,
            call: call_id.clone(),
            tool: "write_file".into(),
            arguments: r#"{"path":"out.txt"}"#.into(),
            digest: digest.clone(),
            capabilities: [Capability::WriteWorkspace].into_iter().collect(),
            requested_at: 1,
        });

        let first = mirror.update(&thread);
        assert!(matches!(
            &first[0],
            StreamEventPayload::ReasoningDelta { delta, .. } if delta == "think "
        ));
        assert!(matches!(
            &first[1],
            StreamEventPayload::TextDelta { delta, .. } if delta == "hel"
        ));
        assert!(matches!(
            &first[2],
            StreamEventPayload::ApprovalRequired { approval_id: id, digest: d, .. }
            if *id == approval_id && *d == digest
        ));

        thread.messages[0].text.push_str("lo");
        thread.messages[0].reasoning.push_str("more");
        let second = mirror.update(&thread);
        assert_eq!(second.len(), 2);
        assert!(matches!(
            &second[0],
            StreamEventPayload::ReasoningDelta { delta, .. } if delta == "more"
        ));
        assert!(matches!(
            &second[1],
            StreamEventPayload::TextDelta { delta, .. } if delta == "lo"
        ));
    }

    #[test]
    fn int_019_clap_parses_chat_ndjson_and_json_schema_flags() {
        let thread = Id::new_v4();
        let thread_str = thread.to_string();

        let parsed = crate::native::parse_chat_args(&[
            "agent206",
            "chat",
            &thread_str,
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--json-schema",
            "output.schema.json",
        ])
        .unwrap()
        .expect("expected Action::Chat");
        assert_eq!(parsed.thread, thread);
        assert_eq!(parsed.text, None);
        assert!(parsed.images.is_empty());
        assert_eq!(parsed.input_format, InputFormat::StreamJson);
        assert_eq!(parsed.output_format, OutputFormat::StreamJson);
        assert_eq!(
            parsed.json_schema,
            Some(PathBuf::from("output.schema.json"))
        );

        // Default text mode preserves positional TEXT compatibility.
        let legacy = crate::native::parse_chat_args(&["agent206", "chat", &thread_str, "hello"])
            .unwrap()
            .expect("expected Action::Chat");
        assert_eq!(legacy.text.as_deref(), Some("hello"));
        assert_eq!(legacy.input_format, InputFormat::Text);
        assert_eq!(legacy.output_format, OutputFormat::Text);
        assert_eq!(legacy.json_schema, None);

        // Unknown format names are rejected by clap.
        assert!(
            crate::native::parse_chat_args(&[
                "agent206",
                "chat",
                &thread_str,
                "--output-format",
                "xml",
            ])
            .is_err()
        );
    }

    #[tokio::test]
    async fn int_019_stream_json_dispatches_steer_and_cancel_through_gateway() {
        let gateway = MockGateway::new("done");
        let prepared = PreparedChat {
            thread: gateway.thread_id(),
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let input_bytes = concat!(
            "{\"type\":\"steer\",\"text\":\"keep it brief\"}\n",
            "{\"type\":\"cancel\"}\n",
            "{\"type\":\"user_message\",\"text\":\"hello\"}\n"
        )
        .as_bytes();
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(input_bytes),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap();

        let cmds = gateway.commands.lock().unwrap();
        assert!(cmds.iter().any(|c| matches!(
            c,
            Command::Steer { text, .. } if text == "keep it brief"
        )));
        assert!(cmds.iter().any(|c| matches!(c, Command::CancelRun { .. })));
        assert!(cmds.iter().any(|c| matches!(
            c,
            Command::Send { text, .. } if text == "hello"
        )));
    }

    // Regression test for Finding 1: ChannelReader never blocks shutdown when sender stays open.
    #[tokio::test]
    async fn int_019_channel_reader_drops_cleanly_when_sender_stays_open() {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tx.send(Ok(b"{\"type\":\"user_message\",\"text\":\"hi\"}\n".to_vec()))
            .await
            .unwrap();
        let mut reader = BoundedLineReader::new(
            tokio::io::BufReader::new(ChannelReader::from_receiver(rx)),
            MAX_NDJSON_LINE_BYTES,
        );
        let first = reader.next_line().await.unwrap();
        assert_eq!(
            first.as_deref(),
            Some(r#"{"type":"user_message","text":"hi"}"#)
        );
        // Dropping the reader while `tx` is still alive closes the channel immediately.
        drop(reader);
        assert!(tx.is_closed());
    }

    // Regression test for Finding 2: queued user messages must not block cancel/steer,
    // and excess queued user messages must receive an explicit error without blocking controls.
    #[tokio::test]
    async fn int_019_queued_user_messages_do_not_block_cancel_and_enforce_queue_bound() {
        #[derive(Clone)]
        struct ApprovalWaitGateway {
            thread: Arc<Mutex<Thread>>,
            commands: Arc<Mutex<Vec<Command>>>,
            cancel_notify: Arc<tokio::sync::Notify>,
            admitted_notify: Arc<tokio::sync::Notify>,
            first_turn_started: Arc<std::sync::atomic::AtomicBool>,
        }

        impl GatewayClient for ApprovalWaitGateway {
            async fn call(&self, body: Command) -> Result<Reply, ClientError> {
                self.commands.lock().unwrap().push(body.clone());
                match body {
                    Command::Snapshot => {
                        let thread = self.thread.lock().unwrap().clone();
                        Ok(Reply::Snapshot(Box::new(Snapshot {
                            settings: Settings::default(),
                            threads: vec![thread],
                            projects: vec![],
                            catalogs: vec![],
                            downloads: vec![],
                            plugins: vec![],
                            messengers: vec![],
                            last_event: 1,
                            managed_joshua_provider: None,
                            joshua_instances: vec![],
                            mcp_servers: vec![],
                            jobs: vec![],
                            extension_proposals: vec![],
                            goals: vec![],
                            work_items: vec![],
                            staffing: vec![],
                        })))
                    }
                    Command::Events { .. } => Ok(Reply::Events(vec![])),
                    Command::Send { text, .. } => {
                        let is_first = !self
                            .first_turn_started
                            .swap(true, std::sync::atomic::Ordering::SeqCst);
                        {
                            let mut thread = self.thread.lock().unwrap();
                            thread.messages.push(Message::new(
                                Role::User,
                                text.clone(),
                                1,
                                CodingBackend::Native,
                            ));
                            thread.state = RunState::Running;
                        }
                        if is_first {
                            self.admitted_notify.notify_waiters();
                            // Wait indefinitely until CancelRunOf arrives (simulating an approval wait).
                            self.cancel_notify.notified().await;
                            let mut thread = self.thread.lock().unwrap();
                            thread.state = RunState::Cancelled;
                            Ok(Reply::Thread(Box::new(thread.clone())))
                        } else {
                            let mut thread = self.thread.lock().unwrap();
                            thread.messages.push(Message::new(
                                Role::Assistant,
                                format!("done: {text}"),
                                2,
                                CodingBackend::Native,
                            ));
                            thread.state = RunState::Complete;
                            Ok(Reply::Thread(Box::new(thread.clone())))
                        }
                    }
                    Command::CancelRunOf { message, .. } => {
                        let matches_user = self
                            .thread
                            .lock()
                            .unwrap()
                            .messages
                            .iter()
                            .any(|m| m.id == message && m.role == Role::User);
                        if matches_user {
                            self.cancel_notify.notify_waiters();
                            Ok(Reply::Ok)
                        } else {
                            Ok(Reply::Error(ErrorReport::new(
                                ErrorKind::NotFound,
                                "that message's run is not running",
                            )))
                        }
                    }
                    Command::CancelRun { .. } => Ok(Reply::Ok),
                    _ => Ok(Reply::Ok),
                }
            }
        }

        // Part A: queue one follow-up message, then send cancel while turn 1 is blocked.
        let thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        let thread_id = thread.id;
        let gateway = ApprovalWaitGateway {
            thread: Arc::new(Mutex::new(thread)),
            commands: Arc::new(Mutex::new(Vec::new())),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
            admitted_notify: Arc::new(tokio::sync::Notify::new()),
            first_turn_started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let prepared = PreparedChat {
            thread: thread_id,
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let input = concat!(
            "{\"type\":\"user_message\",\"text\":\"turn 1\"}\n",
            "{\"type\":\"user_message\",\"text\":\"turn 2\"}\n",
            "{\"type\":\"cancel\"}\n"
        )
        .as_bytes();
        let mut stdin =
            BoundedLineReader::new(tokio::io::BufReader::new(input), MAX_NDJSON_LINE_BYTES);
        let mut stdout = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(3),
            run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout),
        )
        .await
        .expect("cancel after queued message must not deadlock")
        .unwrap();

        {
            let cmds = gateway.commands.lock().unwrap();
            assert!(
                cmds.iter()
                    .any(|c| matches!(c, Command::CancelRunOf { .. })),
                "expected CancelRunOf for turn 1, got {cmds:?}"
            );
            assert!(
                !cmds.iter().any(|c| matches!(c, Command::CancelRun { .. })),
                "active-turn cancel must not use thread-wide CancelRun"
            );
        }
        let events: Vec<Value> = String::from_utf8(stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let completions: Vec<&Value> = events
            .iter()
            .filter(|e| e["type"] == "turn_complete")
            .collect();
        assert_eq!(completions.len(), 2);
        assert_eq!(completions[0]["turn"], json!(1));
        assert_eq!(completions[0]["state"], json!("Cancelled"));
        assert_eq!(completions[1]["turn"], json!(2));
        assert_eq!(completions[1]["state"], json!("Complete"));
        assert_eq!(completions[1]["text"], json!("done: turn 2"));

        // Part B: exceeding MAX_QUEUED_USER_MESSAGES emits an explicit error without blocking cancel.
        let thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        let thread_id = thread.id;
        let gateway = ApprovalWaitGateway {
            thread: Arc::new(Mutex::new(thread)),
            commands: Arc::new(Mutex::new(Vec::new())),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
            admitted_notify: Arc::new(tokio::sync::Notify::new()),
            first_turn_started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let prepared = PreparedChat {
            thread: thread_id,
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let mut overflow_input = String::from("{\"type\":\"user_message\",\"text\":\"active\"}\n");
        for i in 0..=MAX_QUEUED_USER_MESSAGES {
            overflow_input.push_str(&format!(
                "{{\"type\":\"user_message\",\"text\":\"queued-{i}\"}}\n"
            ));
        }
        overflow_input.push_str("{\"type\":\"cancel\"}\n");
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(overflow_input.as_bytes()),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        let err = tokio::time::timeout(
            Duration::from_secs(3),
            run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout),
        )
        .await
        .expect("cancel after queue overflow must not deadlock")
        .unwrap_err();
        assert!(matches!(
            err,
            NdjsonError::InputQueueFull {
                max_queued: MAX_QUEUED_USER_MESSAGES
            }
        ));
        let events: Vec<Value> = String::from_utf8(stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let error_events: Vec<&Value> = events.iter().filter(|e| e["type"] == "error").collect();
        assert_eq!(error_events.len(), 1);
        assert_eq!(error_events[0]["error"]["kind"], json!("Conflict"));
    }

    // Regression test for Finding 3: unsupported JSON Schema keywords must fail at compile time.
    #[test]
    fn int_019_schema_rejects_unsupported_keywords_and_allows_annotations() {
        let with_ref = JsonSchema::parse_str(
            r##"{"$ref":"#/definitions/Result","definitions":{"Result":{"type":"integer"}}}"##,
        )
        .unwrap_err();
        assert!(matches!(
            with_ref,
            SchemaError::InvalidSchema {
                ref path,
                reason: SchemaSyntaxReason::UnsupportedKeyword(ref kw),
            } if path == "/$ref" && kw == "$ref"
        ));

        let with_pattern = JsonSchema::parse_str(
            r#"{"type":"object","properties":{"code":{"type":"string","pattern":"^[A-Z]+$"}}}"#,
        )
        .unwrap_err();
        assert!(matches!(
            with_pattern,
            SchemaError::InvalidSchema {
                ref path,
                reason: SchemaSyntaxReason::UnsupportedKeyword(ref kw),
            } if path == "/properties/code/pattern" && kw == "pattern"
        ));

        for unsupported in [
            r#"{"type":"string","format":"email"}"#,
            r#"{"type":"integer","multipleOf":2}"#,
            r#"{"not":{"type":"null"}}"#,
            r#"{"if":{"type":"string"},"then":{"minLength":1}}"#,
            r#"{"type":"array","uniqueItems":true}"#,
            r#"{"type":"string","minlength":1}"#,
        ] {
            let err = JsonSchema::parse_str(unsupported).unwrap_err();
            assert!(
                matches!(
                    err,
                    SchemaError::InvalidSchema {
                        reason: SchemaSyntaxReason::UnsupportedKeyword(_),
                        ..
                    }
                ),
                "expected UnsupportedKeyword for {unsupported}, got {err:?}"
            );
        }

        // Standard non-validating annotations remain accepted.
        let annotated = JsonSchema::parse_str(
            r#"{
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": "https://example.test/result.schema.json",
                "$comment": "generated schema metadata",
                "title": "Result",
                "description": "Structured task outcome",
                "default": {"ok": true},
                "examples": [{"ok": true}],
                "readOnly": false,
                "writeOnly": false,
                "deprecated": false,
                "type": "object",
                "required": ["ok"],
                "properties": {
                    "ok": { "type": "boolean", "description": "success flag" }
                }
            }"#,
        )
        .unwrap();
        assert!(annotated.validate_response_text(r#"{"ok":true}"#).is_ok());
        assert!(annotated.validate_response_text(r#"{"ok":"no"}"#).is_err());
    }

    // Regression test for Finding 4: stream input requires stream output; multi-turn NDJSON works;
    // single-turn text output remains valid TOML.
    #[tokio::test]
    async fn int_019_stream_input_requires_stream_output_and_multi_turn_works() {
        let thread_id = Id::new_v4();
        let err = PreparedChat::prepare(&ChatOptions {
            thread: thread_id,
            text: None,
            images: vec![],
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::Text,
            json_schema: None,
        })
        .err()
        .expect("stream-json input with text output must be rejected");
        assert!(matches!(err, NdjsonError::InvalidArguments(_)));

        // Single-turn text output with --json-schema produces valid TOML.
        let gateway = MockGateway::new(r#"{"ok":true}"#);
        let schema = JsonSchema::parse_str(r#"{"type":"object","required":["ok"]}"#).unwrap();
        let prepared = PreparedChat {
            thread: gateway.thread_id(),
            text: Some("check".into()),
            input_format: InputFormat::Text,
            output_format: OutputFormat::Text,
            schema: Some(schema),
        };
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(tokio::io::empty()),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap();
        let parsed_toml: Reply = toml::from_str(&String::from_utf8(stdout).unwrap()).unwrap();
        assert!(matches!(parsed_toml, Reply::Thread(_)));

        // Two successful turns in stream-json/stream-json mode emit valid NDJSON for both turns.
        let gateway = MockGateway::new("ok");
        let prepared = PreparedChat {
            thread: gateway.thread_id(),
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let input = concat!(
            "{\"type\":\"user_message\",\"text\":\"first\"}\n",
            "{\"type\":\"user_message\",\"text\":\"second\"}\n"
        )
        .as_bytes();
        let mut stdin =
            BoundedLineReader::new(tokio::io::BufReader::new(input), MAX_NDJSON_LINE_BYTES);
        let mut stdout = Vec::new();
        run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap();
        let events: Vec<Value> = String::from_utf8(stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let turns: Vec<u64> = events
            .iter()
            .filter(|e| e["type"] == "turn_complete")
            .map(|e| e["turn"].as_u64().unwrap())
            .collect();
        assert_eq!(turns, vec![1, 2]);
    }

    // Regression test for Finding 5: malformed input during an unadmitted busy Send must never
    // cancel an unrelated run, and early cancel waits for admission and uses CancelRunOf only.
    #[tokio::test]
    async fn int_019_malformed_input_during_busy_send_does_not_cancel_unrelated_run() {
        #[derive(Clone)]
        struct BusyGateway {
            thread: Arc<Mutex<Thread>>,
            commands: Arc<Mutex<Vec<Command>>>,
        }

        impl GatewayClient for BusyGateway {
            async fn call(&self, body: Command) -> Result<Reply, ClientError> {
                self.commands.lock().unwrap().push(body.clone());
                match body {
                    Command::Snapshot => {
                        let thread = self.thread.lock().unwrap().clone();
                        Ok(Reply::Snapshot(Box::new(Snapshot {
                            settings: Settings::default(),
                            threads: vec![thread],
                            projects: vec![],
                            catalogs: vec![],
                            downloads: vec![],
                            plugins: vec![],
                            messengers: vec![],
                            last_event: 1,
                            managed_joshua_provider: None,
                            joshua_instances: vec![],
                            mcp_servers: vec![],
                            jobs: vec![],
                            extension_proposals: vec![],
                            goals: vec![],
                            work_items: vec![],
                            staffing: vec![],
                        })))
                    }
                    Command::Events { .. } => Ok(Reply::Events(vec![])),
                    Command::Send { .. } => {
                        // Delay busy rejection long enough for stdin's malformed line to be read first.
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        Ok(Reply::Error(ErrorReport::new(
                            ErrorKind::Conflict,
                            "conversation already has an active run",
                        )))
                    }
                    _ => Ok(Reply::Ok),
                }
            }
        }

        let mut thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        thread.messages.push(Message::new(
            Role::User,
            "desktop prompt".into(),
            1,
            CodingBackend::Native,
        ));
        thread.state = RunState::Running;
        let thread_id = thread.id;
        let gateway = BusyGateway {
            thread: Arc::new(Mutex::new(thread)),
            commands: Arc::new(Mutex::new(Vec::new())),
        };
        let prepared = PreparedChat {
            thread: thread_id,
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let input = concat!(
            "{\"type\":\"user_message\",\"text\":\"cli prompt\"}\n",
            "{bad json\n"
        )
        .as_bytes();
        let mut stdin =
            BoundedLineReader::new(tokio::io::BufReader::new(input), MAX_NDJSON_LINE_BYTES);
        let mut stdout = Vec::new();
        let err = run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap_err();
        assert!(matches!(err, NdjsonError::InvalidInputJson { line: 2, .. }));

        let cmds = gateway.commands.lock().unwrap();
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, Command::CancelRun { .. } | Command::CancelRunOf { .. })),
            "unadmitted send + malformed input must not cancel an unrelated run; saw {cmds:?}"
        );
    }

    #[tokio::test]
    async fn int_019_early_cancel_waits_for_admission_and_cancels_own_run_only() {
        #[derive(Clone)]
        struct DelayedAdmitGateway {
            thread: Arc<Mutex<Thread>>,
            commands: Arc<Mutex<Vec<Command>>>,
            cancel_notify: Arc<tokio::sync::Notify>,
        }

        impl GatewayClient for DelayedAdmitGateway {
            async fn call(&self, body: Command) -> Result<Reply, ClientError> {
                self.commands.lock().unwrap().push(body.clone());
                match body {
                    Command::Snapshot => {
                        let thread = self.thread.lock().unwrap().clone();
                        Ok(Reply::Snapshot(Box::new(Snapshot {
                            settings: Settings::default(),
                            threads: vec![thread],
                            projects: vec![],
                            catalogs: vec![],
                            downloads: vec![],
                            plugins: vec![],
                            messengers: vec![],
                            last_event: 1,
                            managed_joshua_provider: None,
                            joshua_instances: vec![],
                            mcp_servers: vec![],
                            jobs: vec![],
                            extension_proposals: vec![],
                            goals: vec![],
                            work_items: vec![],
                            staffing: vec![],
                        })))
                    }
                    Command::Events { .. } => Ok(Reply::Events(vec![])),
                    Command::Send { text, .. } => {
                        // Delay admission so `cancel` arrives on stdin before `Send` is admitted.
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        {
                            let mut thread = self.thread.lock().unwrap();
                            thread.messages.push(Message::new(
                                Role::User,
                                text,
                                1,
                                CodingBackend::Native,
                            ));
                            thread.state = RunState::Running;
                        }
                        self.cancel_notify.notified().await;
                        let mut thread = self.thread.lock().unwrap();
                        thread.state = RunState::Cancelled;
                        Ok(Reply::Thread(Box::new(thread.clone())))
                    }
                    Command::CancelRunOf { message, .. } => {
                        let found = self
                            .thread
                            .lock()
                            .unwrap()
                            .messages
                            .iter()
                            .any(|m| m.id == message && m.role == Role::User);
                        if found {
                            self.cancel_notify.notify_waiters();
                            Ok(Reply::Ok)
                        } else {
                            Ok(Reply::Error(ErrorReport::new(
                                ErrorKind::NotFound,
                                "that message's run is not running",
                            )))
                        }
                    }
                    _ => Ok(Reply::Ok),
                }
            }
        }

        let thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        let thread_id = thread.id;
        let gateway = DelayedAdmitGateway {
            thread: Arc::new(Mutex::new(thread)),
            commands: Arc::new(Mutex::new(Vec::new())),
            cancel_notify: Arc::new(tokio::sync::Notify::new()),
        };
        let prepared = PreparedChat {
            thread: thread_id,
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let input = concat!(
            "{\"type\":\"user_message\",\"text\":\"hello\"}\n",
            "{\"type\":\"cancel\"}\n"
        )
        .as_bytes();
        let mut stdin =
            BoundedLineReader::new(tokio::io::BufReader::new(input), MAX_NDJSON_LINE_BYTES);
        let mut stdout = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(3),
            run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout),
        )
        .await
        .expect("early cancel must land once admitted")
        .unwrap();

        let cmds = gateway.commands.lock().unwrap();
        assert!(
            !cmds.iter().any(|c| matches!(c, Command::CancelRun { .. })),
            "must never send thread-wide CancelRun during active turn"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c, Command::CancelRunOf { .. })),
            "must send CancelRunOf once admission is observed"
        );
    }

    // Regression test for Finding 6: rejected control commands surface as non-zero exit errors.
    #[tokio::test]
    async fn int_019_rejected_steer_emits_single_error_and_returns_failure() {
        #[derive(Clone)]
        struct RejectSteerGateway {
            thread: Arc<Mutex<Thread>>,
        }

        impl GatewayClient for RejectSteerGateway {
            async fn call(&self, body: Command) -> Result<Reply, ClientError> {
                match body {
                    Command::Snapshot => {
                        let thread = self.thread.lock().unwrap().clone();
                        Ok(Reply::Snapshot(Box::new(Snapshot {
                            settings: Settings::default(),
                            threads: vec![thread],
                            projects: vec![],
                            catalogs: vec![],
                            downloads: vec![],
                            plugins: vec![],
                            messengers: vec![],
                            last_event: 1,
                            managed_joshua_provider: None,
                            joshua_instances: vec![],
                            mcp_servers: vec![],
                            jobs: vec![],
                            extension_proposals: vec![],
                            goals: vec![],
                            work_items: vec![],
                            staffing: vec![],
                        })))
                    }
                    Command::Steer { .. } => Ok(Reply::Error(ErrorReport::new(
                        ErrorKind::Conflict,
                        "the conversation has no native run taking messages",
                    ))),
                    _ => Ok(Reply::Ok),
                }
            }
        }

        let thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        let thread_id = thread.id;
        let gateway = RejectSteerGateway {
            thread: Arc::new(Mutex::new(thread)),
        };
        let prepared = PreparedChat {
            thread: thread_id,
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let input = b"{\"type\":\"steer\",\"text\":\"too late\"}\n";
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(input.as_slice()),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        let err = run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            NdjsonError::GatewayReply(ref report) if report.kind == ErrorKind::Conflict
        ));
        let events: Vec<Value> = String::from_utf8(stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let error_events: Vec<&Value> = events.iter().filter(|e| e["type"] == "error").collect();
        assert_eq!(
            error_events.len(),
            1,
            "rejected steer error must be emitted once, not duplicated"
        );
        assert_eq!(error_events[0]["error"]["kind"], json!("Conflict"));
    }

    // Regression test for Finding 7: Codex text/reasoning replacements emit replace events
    // and reset the mirror baseline so subsequent deltas keep streaming.
    #[test]
    fn int_019_mirror_emits_replace_and_resumes_deltas_after_codex_correction() {
        let mut thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        let mut mirror = StreamMirror::after(&thread, "go");

        let mut msg = Message::new(
            Role::Assistant,
            "Running tests".into(),
            1,
            CodingBackend::Codex,
        );
        msg.reasoning = "checking unit tests".into();
        let msg_id = msg.id;
        thread.messages.push(msg);

        let first = mirror.update(&thread);
        assert_eq!(
            first,
            vec![
                StreamEventPayload::ReasoningDelta {
                    message_id: msg_id,
                    delta: "checking unit tests".into(),
                },
                StreamEventPayload::TextDelta {
                    message_id: msg_id,
                    delta: "Running tests".into(),
                },
            ]
        );

        // Codex replaces the completed item's text and reasoning with a new prefix.
        thread.messages[0].text = "Tests passed".into();
        thread.messages[0].reasoning = "verified all suites".into();
        let second = mirror.update(&thread);
        assert_eq!(
            second,
            vec![
                StreamEventPayload::ReasoningReplace {
                    message_id: msg_id,
                    text: "verified all suites".into(),
                },
                StreamEventPayload::TextReplace {
                    message_id: msg_id,
                    text: "Tests passed".into(),
                },
            ]
        );

        // Subsequent appends stream cleanly as deltas relative to the replaced baseline.
        thread.messages[0].text.push_str("\nAll green");
        thread.messages[0].reasoning.push_str(" (0 failed)");
        let third = mirror.update(&thread);
        assert_eq!(
            third,
            vec![
                StreamEventPayload::ReasoningDelta {
                    message_id: msg_id,
                    delta: " (0 failed)".into(),
                },
                StreamEventPayload::TextDelta {
                    message_id: msg_id,
                    delta: "\nAll green".into(),
                },
            ]
        );
    }

    #[test]
    fn int_019_structured_output_wire_text_keeps_exact_numeric_literals() {
        let schema = JsonSchema::parse_str(
            r#"{"type":"object","properties":{"n":{"const":9007199254740993.0},"s":{"type":"string"}}}"#,
        )
        .unwrap();
        let response = "{\n  \"n\": 9007199254740993.0,\n  \"s\": \"a  b\\\" c\"\n}\n";
        let structured = schema.validate_response_text(response).unwrap();
        let event = StreamEvent::new(
            Id::new_v4(),
            StreamEventPayload::TurnComplete {
                turn: 1,
                state: RunState::Complete,
                message_id: None,
                text: response.to_owned(),
                usage: None,
                structured_output: Some(structured),
            },
        );
        let line = event.to_json_line().unwrap();
        assert!(!line.contains('\n'));
        assert!(line.contains(r#""structured_output":{"n":9007199254740993.0,"s":"a  b\" c"}"#));

        // The literal on the wire still satisfies the schema that accepted it.
        let wire: &RawValue = serde_json::from_str::<&RawValue>(&line).unwrap();
        #[derive(Deserialize)]
        struct Wire<'a> {
            #[serde(borrow)]
            structured_output: &'a RawValue,
        }
        let wire: Wire<'_> = serde_json::from_str(wire.get()).unwrap();
        assert!(
            schema
                .validate_response_text(wire.structured_output.get())
                .is_ok()
        );
    }

    #[tokio::test]
    async fn int_019_structured_output_wire_deduplicates_repeated_keys_for_typed_clients() {
        let response =
            r#"{"count":"unknown","count":3,"nested":{"\u006e":"bad","n":9007199254740993.0}}"#;
        let schema = JsonSchema::parse_str(
            r#"{
                "type": "object",
                "required": ["count", "nested"],
                "properties": {
                    "count": { "type": "integer" },
                    "nested": {
                        "type": "object",
                        "required": ["n"],
                        "properties": {
                            "n": { "const": 9007199254740993.0 }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        // Last duplicate member is invalid -> schema validation must reject.
        assert!(
            schema
                .validate_response_text(
                    r#"{"count":3,"count":"unknown","nested":{"n":9007199254740993.0}}"#,
                )
                .is_err()
        );

        let gateway = MockGateway::new(response);
        let prepared = PreparedChat {
            thread: gateway.thread_id(),
            text: Some("emit structured json".into()),
            input_format: InputFormat::Text,
            output_format: OutputFormat::StreamJson,
            schema: Some(schema.clone()),
        };
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(tokio::io::empty()),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap();

        let text = String::from_utf8(stdout).unwrap();
        let turn_complete_line = text
            .lines()
            .last()
            .expect("expected turn_complete NDJSON line");

        // A client deserializing structured_output into a typed Rust struct
        // rejects duplicate object keys; it must decode cleanly and observe
        // only the validated member values.
        #[derive(Debug, Deserialize)]
        struct TypedNested<'a> {
            #[serde(borrow)]
            n: &'a RawValue,
        }
        #[derive(Debug, Deserialize)]
        struct TypedOutput<'a> {
            count: i64,
            #[serde(borrow)]
            nested: TypedNested<'a>,
        }
        #[derive(Deserialize)]
        struct WireTurnComplete<'a> {
            #[serde(rename = "type")]
            kind: &'a str,
            #[serde(borrow)]
            structured_output: TypedOutput<'a>,
        }
        #[derive(Deserialize)]
        struct WireRawOutput<'a> {
            #[serde(borrow)]
            structured_output: &'a RawValue,
        }

        let decoded: WireTurnComplete<'_> = serde_json::from_str(turn_complete_line).unwrap();
        assert_eq!(decoded.kind, "turn_complete");
        assert_eq!(decoded.structured_output.count, 3);
        assert_eq!(
            decoded.structured_output.nested.n.get(),
            "9007199254740993.0"
        );

        let raw: WireRawOutput<'_> = serde_json::from_str(turn_complete_line).unwrap();
        assert_eq!(
            raw.structured_output.get(),
            r#"{"count":3,"nested":{"n":9007199254740993.0}}"#
        );
        assert!(
            schema
                .validate_response_text(raw.structured_output.get())
                .is_ok()
        );
    }

    // Regression test for Finding 8: exact numeric comparison without f64 rounding.
    #[test]
    fn int_019_schema_compares_large_integers_and_decimals_without_f64_rounding() {
        // Const: 9007199254740992.0 must NOT match 9007199254740993.
        let const_schema = JsonSchema::parse_str(r#"{"const":9007199254740993}"#).unwrap();
        assert!(
            const_schema
                .validate_response_text("9007199254740992.0")
                .is_err()
        );
        assert!(
            const_schema
                .validate_response_text("9007199254740993.0")
                .is_ok()
        );
        assert!(
            const_schema
                .validate_response_text("9007199254740993")
                .is_ok()
        );
        assert!(
            const_schema
                .validate(&json!(9007199254740992.0_f64))
                .is_err()
        );

        // Reverse: 9007199254740993.0 must NOT match 9007199254740992.
        let const_even = JsonSchema::parse_str(r#"{"const":9007199254740992}"#).unwrap();
        assert!(
            const_even
                .validate_response_text("9007199254740993.0")
                .is_err()
        );
        assert!(
            const_even
                .validate_response_text("9007199254740992.0")
                .is_ok()
        );

        // Enum & bounds above 2^53.
        let enum_schema = JsonSchema::parse_str(r#"{"enum":[9007199254740993]}"#).unwrap();
        assert!(
            enum_schema
                .validate_response_text("9007199254740992.0")
                .is_err()
        );
        assert!(
            enum_schema
                .validate_response_text("9007199254740993.0")
                .is_ok()
        );

        let min_schema = JsonSchema::parse_str(r#"{"minimum":9007199254740993}"#).unwrap();
        assert!(
            min_schema
                .validate_response_text("9007199254740992.0")
                .is_err()
        );
        assert!(
            min_schema
                .validate_response_text("9007199254740992.9")
                .is_err()
        );
        assert!(
            min_schema
                .validate_response_text("9007199254740993.0")
                .is_ok()
        );

        let ex_min_schema =
            JsonSchema::parse_str(r#"{"exclusiveMinimum":9007199254740992}"#).unwrap();
        assert!(
            ex_min_schema
                .validate_response_text("9007199254740992.0")
                .is_err()
        );
        assert!(
            ex_min_schema
                .validate_response_text("9007199254740992.1")
                .is_ok()
        );

        let max_schema = JsonSchema::parse_str(r#"{"maximum":9007199254740992}"#).unwrap();
        assert!(
            max_schema
                .validate_response_text("9007199254740992.1")
                .is_err()
        );
        assert!(
            max_schema
                .validate_response_text("9007199254740993.0")
                .is_err()
        );
        assert!(
            max_schema
                .validate_response_text("9007199254740992.0")
                .is_ok()
        );

        // Large non-integer decimal must NOT pass `type: "integer"`.
        let int_schema = JsonSchema::parse_str(r#"{"type":"integer"}"#).unwrap();
        assert!(
            int_schema
                .validate_response_text("9007199254740992.5")
                .is_err()
        );
        assert!(
            int_schema
                .validate_response_text("9007199254740993.0")
                .is_ok()
        );

        // Negative large integers and scientific notation.
        let neg_schema = JsonSchema::parse_str(r#"{"const":-9007199254740993}"#).unwrap();
        assert!(
            neg_schema
                .validate_response_text("-9007199254740992.0")
                .is_err()
        );
        assert!(
            neg_schema
                .validate_response_text("-9007199254740993.0")
                .is_ok()
        );

        let sci_schema = JsonSchema::parse_str(r#"{"const":1000}"#).unwrap();
        assert!(sci_schema.validate_response_text("1e3").is_ok());
        assert!(sci_schema.validate_response_text("1.00e+3").is_ok());
        assert!(sci_schema.validate_response_text("1.0001e3").is_err());
    }

    #[tokio::test]
    async fn int_019_structured_output_rejects_unrepresentable_exponent_without_rounding() {
        let response =
            r#"{"tiny":1e-9999999999999999999999999999999999999999,"id":9007199254740993.0}"#;
        let schema = JsonSchema::parse_str(r#"{"type":"object"}"#).unwrap();

        // Direct validation must fail instead of falling back to serde_json's
        // rounded Value (which would turn tiny into 0 and id into 9007199254740992).
        let err = schema.validate_response_text(response).unwrap_err();
        let SchemaError::ValidationFailed { violations } = err else {
            panic!("expected ValidationFailed, got {err:?}");
        };
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].path, "/");

        // End-to-end turn must fail with a schema error and never publish a
        // turn_complete event with rounded structured_output.
        let gateway = MockGateway::new(response);
        let prepared = PreparedChat {
            thread: gateway.thread_id(),
            text: Some("emit structured json".into()),
            input_format: InputFormat::Text,
            output_format: OutputFormat::StreamJson,
            schema: Some(schema),
        };
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(tokio::io::empty()),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        let run_err = run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout)
            .await
            .unwrap_err();
        assert!(matches!(
            run_err,
            NdjsonError::Schema(SchemaError::ValidationFailed { .. })
        ));

        let output = String::from_utf8(stdout).unwrap();
        assert!(!output.contains(r#""type":"turn_complete""#));
        assert!(!output.contains("structured_output"));
        assert!(!output.contains("9007199254740992"));
    }

    #[tokio::test]
    async fn int_019_cancelling_state_waits_until_settled_to_cancelled() {
        #[derive(Clone)]
        struct SettlingCancelGateway {
            thread: Arc<Mutex<Thread>>,
            polls_left: Arc<Mutex<u32>>,
        }

        impl GatewayClient for SettlingCancelGateway {
            async fn call(&self, body: Command) -> Result<Reply, ClientError> {
                match body {
                    Command::Snapshot => {
                        let mut thread = self.thread.lock().unwrap();
                        if thread.state == RunState::Cancelling {
                            let mut polls_left = self.polls_left.lock().unwrap();
                            if *polls_left > 0 {
                                *polls_left -= 1;
                            } else {
                                let mut assistant = Message::new(
                                    Role::Assistant,
                                    "partial before cancel".into(),
                                    2,
                                    CodingBackend::Native,
                                );
                                assistant.reasoning.clear();
                                thread.messages.push(assistant);
                                thread.state = RunState::Cancelled;
                            }
                        }
                        Ok(Reply::Snapshot(Box::new(Snapshot {
                            settings: Settings::default(),
                            threads: vec![thread.clone()],
                            projects: vec![],
                            catalogs: vec![],
                            downloads: vec![],
                            plugins: vec![],
                            messengers: vec![],
                            last_event: 2,
                            managed_joshua_provider: None,
                            joshua_instances: vec![],
                            mcp_servers: vec![],
                            jobs: vec![],
                            extension_proposals: vec![],
                            goals: vec![],
                            work_items: vec![],
                            staffing: vec![],
                        })))
                    }
                    Command::Events { .. } => Ok(Reply::Events(vec![])),
                    Command::Send { text, .. } => {
                        let mut thread = self.thread.lock().unwrap();
                        thread.messages.push(Message::new(
                            Role::User,
                            text,
                            1,
                            CodingBackend::Native,
                        ));
                        thread.state = RunState::Cancelling;
                        Ok(Reply::Thread(Box::new(thread.clone())))
                    }
                    _ => Ok(Reply::Ok),
                }
            }
        }

        // Stream-json input session waits for Cancelling -> Cancelled and emits turn_complete.
        let thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        let thread_id = thread.id;
        let gateway = SettlingCancelGateway {
            thread: Arc::new(Mutex::new(thread)),
            polls_left: Arc::new(Mutex::new(1)),
        };
        let prepared = PreparedChat {
            thread: thread_id,
            text: None,
            input_format: InputFormat::StreamJson,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let input = b"{\"type\":\"user_message\",\"text\":\"stop soon\"}\n";
        let mut stdin =
            BoundedLineReader::new(tokio::io::BufReader::new(&input[..]), MAX_NDJSON_LINE_BYTES);
        let mut stdout = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(3),
            run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout),
        )
        .await
        .expect("cancelling turn must settle promptly")
        .unwrap();

        let lines: Vec<Value> = String::from_utf8(stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let completes: Vec<&Value> = lines
            .iter()
            .filter(|v| v["type"] == "turn_complete")
            .collect();
        assert_eq!(completes.len(), 1);
        assert_eq!(completes[0]["state"], "Cancelled");
        assert_eq!(completes[0]["text"], "partial before cancel");
        assert_eq!(*gateway.polls_left.lock().unwrap(), 0);

        // Single-turn mode waits for Cancelling -> Cancelled and returns RunCancelled (not RunFailed).
        let thread = Thread::new(format!("thread-{}", Id::new_v4()), Mode::Code);
        let thread_id = thread.id;
        let gateway = SettlingCancelGateway {
            thread: Arc::new(Mutex::new(thread)),
            polls_left: Arc::new(Mutex::new(1)),
        };
        let prepared = PreparedChat {
            thread: thread_id,
            text: Some("stop soon".into()),
            input_format: InputFormat::Text,
            output_format: OutputFormat::StreamJson,
            schema: None,
        };
        let mut stdin = BoundedLineReader::new(
            tokio::io::BufReader::new(tokio::io::empty()),
            MAX_NDJSON_LINE_BYTES,
        );
        let mut stdout = Vec::new();
        let err = tokio::time::timeout(
            Duration::from_secs(3),
            run_prepared(&gateway, prepared, vec![], &mut stdin, &mut stdout),
        )
        .await
        .expect("single-turn cancelling run must settle promptly")
        .unwrap_err();
        assert!(matches!(err, NdjsonError::RunCancelled));
        assert_eq!(*gateway.polls_left.lock().unwrap(), 0);
    }
}
