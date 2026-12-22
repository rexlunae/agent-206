//! Bounded 5-byte Connect envelope framing codec for `application/connect+json`.
//!
//! Wire format per Connect protocol specification:
//! - Byte 0: `flags` (`u8`)
//!   - `0x00`: uncompressed data message
//!   - `0x02`: uncompressed end-of-stream JSON trailer (with optional `error` object)
//!   - `0x01` (compression bit) and unknown flag bits are rejected cleanly
//! - Bytes 1..5: `length` (`u32`, big-endian)
//! - Bytes 5..(5 + length): UTF-8 JSON payload

use crate::error::{ConnectCode, ConnectError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;

/// Fixed Connect envelope header size in bytes (`flags: u8` + `length: u32 BE`).
pub const HEADER_LEN: usize = 5;

/// Default maximum payload length per envelope frame (1 MiB).
pub const DEFAULT_MAX_FRAME_LEN: usize = 1024 * 1024;

/// Uncompressed data frame flag.
pub const FLAG_DATA: u8 = 0x00;

/// Compression flag bit (rejected unless explicitly negotiated; unsupported here).
pub const FLAG_COMPRESSED: u8 = 0x01;

/// End-of-stream trailer frame flag.
pub const FLAG_END_STREAM: u8 = 0x02;

/// Failures produced when encoding or decoding Connect 5-byte envelopes.
#[derive(Debug, thiserror::Error)]
pub enum EnvelopeError {
    #[error("envelope frame length {length} exceeds maximum allowed {max_len} bytes")]
    FrameTooLarge { length: usize, max_len: usize },

    #[error("compressed Connect envelopes are not supported (flags=0x{flags:02x})")]
    UnsupportedCompression { flags: u8 },

    #[error("unsupported Connect envelope flags: 0x{flags:02x}")]
    UnsupportedFlags { flags: u8 },

    #[error("unexpected end of stream with {remaining} buffered bytes")]
    TruncatedFrame { remaining: usize },

    #[error("expected data frame (0x00), got flags=0x{flags:02x}")]
    UnexpectedFrameFlags { flags: u8 },

    #[error("failed to encode JSON envelope payload")]
    JsonEncode(#[source] serde_json::Error),

    #[error("failed to decode JSON envelope payload")]
    JsonDecode(#[source] serde_json::Error),
}

impl EnvelopeError {
    /// Maps an envelope framing failure to the appropriate Connect error code.
    pub const fn connect_code(&self) -> ConnectCode {
        match self {
            Self::FrameTooLarge { .. } => ConnectCode::ResourceExhausted,
            Self::UnsupportedCompression { .. } => ConnectCode::Unimplemented,
            Self::UnsupportedFlags { .. }
            | Self::TruncatedFrame { .. }
            | Self::UnexpectedFrameFlags { .. }
            | Self::JsonDecode(_) => ConnectCode::InvalidArgument,
            Self::JsonEncode(_) => ConnectCode::Internal,
        }
    }
}

/// One decoded Connect envelope frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeFrame {
    pub flags: u8,
    pub payload: Vec<u8>,
}

impl EnvelopeFrame {
    /// Creates a data frame (`flags = 0x00`).
    pub fn data(payload: Vec<u8>) -> Self {
        Self {
            flags: FLAG_DATA,
            payload,
        }
    }

    /// Creates an end-of-stream trailer frame (`flags = 0x02`).
    pub fn end_stream(payload: Vec<u8>) -> Self {
        Self {
            flags: FLAG_END_STREAM,
            payload,
        }
    }

    /// Returns true if this frame is a data frame (`0x00`).
    pub const fn is_data(&self) -> bool {
        self.flags == FLAG_DATA
    }

    /// Returns true if this frame is an end-of-stream trailer (`0x02`).
    pub const fn is_end_stream(&self) -> bool {
        self.flags == FLAG_END_STREAM
    }

    /// Decodes the UTF-8 JSON payload into `T`.
    pub fn decode_json<T: DeserializeOwned>(&self) -> Result<T, EnvelopeError> {
        serde_json::from_slice(&self.payload).map_err(EnvelopeError::JsonDecode)
    }
}

/// JSON payload carried inside an end-of-stream (`flags = 0x02`) envelope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndStreamEnvelope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ConnectError>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Vec<String>>,
}

impl EndStreamEnvelope {
    /// Clean end-of-stream trailer (`{}`).
    pub fn ok() -> Self {
        Self::default()
    }

    /// Error end-of-stream trailer (`{"error": ...}`).
    pub fn error(error: ConnectError) -> Self {
        Self {
            error: Some(error),
            metadata: BTreeMap::new(),
        }
    }
}

/// Validates Connect envelope flags, rejecting compression and unknown bits.
pub fn validate_flags(flags: u8) -> Result<(), EnvelopeError> {
    if (flags & FLAG_COMPRESSED) != 0 {
        return Err(EnvelopeError::UnsupportedCompression { flags });
    }
    match flags {
        FLAG_DATA | FLAG_END_STREAM => Ok(()),
        _ => Err(EnvelopeError::UnsupportedFlags { flags }),
    }
}

/// Encodes a single Connect envelope frame, enforcing `max_frame_len` and valid flags.
pub fn encode_frame(
    flags: u8,
    payload: &[u8],
    max_frame_len: usize,
) -> Result<Vec<u8>, EnvelopeError> {
    validate_flags(flags)?;
    let max_u32 = u32::MAX as usize;
    let effective_max = max_frame_len.min(max_u32);
    if payload.len() > effective_max {
        return Err(EnvelopeError::FrameTooLarge {
            length: payload.len(),
            max_len: effective_max,
        });
    }
    let length = payload.len() as u32;
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.push(flags);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Serializes `value` as JSON and wraps it in a Connect data (`0x00`) envelope.
pub fn encode_data_json<T: Serialize>(
    value: &T,
    max_frame_len: usize,
) -> Result<Vec<u8>, EnvelopeError> {
    let payload = serde_json::to_vec(value).map_err(EnvelopeError::JsonEncode)?;
    encode_frame(FLAG_DATA, &payload, max_frame_len)
}

/// Serializes an [`EndStreamEnvelope`] as JSON and wraps it in a Connect
/// end-of-stream (`0x02`) envelope.
pub fn encode_end_stream(
    trailer: &EndStreamEnvelope,
    max_frame_len: usize,
) -> Result<Vec<u8>, EnvelopeError> {
    let payload = serde_json::to_vec(trailer).map_err(EnvelopeError::JsonEncode)?;
    encode_frame(FLAG_END_STREAM, &payload, max_frame_len)
}

/// Incremental, bounded decoder for Connect 5-byte envelopes.
#[derive(Debug, Clone)]
pub struct EnvelopeDecoder {
    max_frame_len: usize,
    buffer: Vec<u8>,
}

impl Default for EnvelopeDecoder {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_FRAME_LEN)
    }
}

impl EnvelopeDecoder {
    /// Creates a decoder enforcing `max_frame_len` on every frame header.
    pub fn new(max_frame_len: usize) -> Self {
        Self {
            max_frame_len,
            buffer: Vec::new(),
        }
    }

    /// Returns the configured maximum frame payload length in bytes.
    pub const fn max_frame_len(&self) -> usize {
        self.max_frame_len
    }

    /// Feeds incoming bytes and returns all complete frames decoded so far.
    ///
    /// Invalid flags and oversized frame lengths are rejected immediately as
    /// soon as the 5-byte header is available, before buffering the full payload.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<EnvelopeFrame>, EnvelopeError> {
        let mut frames = Vec::new();
        let mut offset = 0usize;

        while offset < chunk.len() {
            // If we don't yet have a full 5-byte header, fill up to HEADER_LEN first
            // so we can validate flags & length before accepting arbitrary bytes.
            if self.buffer.len() < HEADER_LEN {
                let needed = HEADER_LEN - self.buffer.len();
                let take = needed.min(chunk.len() - offset);
                self.buffer.extend_from_slice(&chunk[offset..offset + take]);
                offset += take;
                if self.buffer.len() < HEADER_LEN {
                    break;
                }
            }

            let flags = self.buffer[0];
            validate_flags(flags)?;
            let payload_len = u32::from_be_bytes([
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
                self.buffer[4],
            ]) as usize;
            if payload_len > self.max_frame_len {
                self.buffer.clear();
                return Err(EnvelopeError::FrameTooLarge {
                    length: payload_len,
                    max_len: self.max_frame_len,
                });
            }

            let frame_total = HEADER_LEN + payload_len;
            let remaining_for_frame = frame_total - self.buffer.len();
            let take = remaining_for_frame.min(chunk.len() - offset);
            self.buffer.extend_from_slice(&chunk[offset..offset + take]);
            offset += take;

            if self.buffer.len() == frame_total {
                let payload = self.buffer[HEADER_LEN..].to_vec();
                self.buffer.clear();
                frames.push(EnvelopeFrame { flags, payload });
            }
        }

        // Handle zero-length frame when buffer ended with exactly HEADER_LEN.
        if self.buffer.len() == HEADER_LEN {
            let flags = self.buffer[0];
            validate_flags(flags)?;
            let payload_len = u32::from_be_bytes([
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
                self.buffer[4],
            ]) as usize;
            if payload_len > self.max_frame_len {
                self.buffer.clear();
                return Err(EnvelopeError::FrameTooLarge {
                    length: payload_len,
                    max_len: self.max_frame_len,
                });
            }
            if payload_len == 0 {
                self.buffer.clear();
                frames.push(EnvelopeFrame {
                    flags,
                    payload: Vec::new(),
                });
            }
        }

        Ok(frames)
    }

    /// Verifies that no partial trailing frame bytes remain at end of input.
    pub fn finish(&self) -> Result<(), EnvelopeError> {
        if self.buffer.is_empty() {
            Ok(())
        } else {
            Err(EnvelopeError::TruncatedFrame {
                remaining: self.buffer.len(),
            })
        }
    }
}
