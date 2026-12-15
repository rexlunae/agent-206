//! MessagePack as an alternative wire format for provider calls
//! (RUN-100..105).
//!
//! A server that speaks MessagePack (Joshua does) negotiates it per request
//! with ordinary HTTP content negotiation: a request body sent as
//! `Content-Type: application/msgpack` is decoded as the equivalent JSON,
//! and a client whose `Accept` ranks MessagePack above JSON (or above
//! `text/event-stream` for a stream) gets MessagePack back. A stream then
//! carries one MessagePack value per event, with no extra framing; each
//! value is the event's JSON `data`, and OpenAI's terminal `[DONE]` arrives
//! as the string `"[DONE]"`.
//!
//! Asking costs nothing: a server that does not know MessagePack ignores the
//! `Accept` preference and answers JSON or SSE, and replies are decoded by
//! the `Content-Type` they carry. Request bodies are different, because a
//! server that cannot read one refuses the request, so a body is sent as
//! MessagePack only to an endpoint that answered in MessagePack before
//! ([`Endpoints`]). An endpoint that later answers in anything else (a
//! server replaced by an older one) is forgotten again.

use serde_json::Value;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

/// The media type sent in `Content-Type` and preferred in `Accept`.
pub const MEDIA_TYPE: &str = "application/msgpack";

/// The MessagePack media types recognised in a reply's `Content-Type`.
const MEDIA_TYPES: [&str; 3] = [
    "application/msgpack",
    "application/x-msgpack",
    "application/vnd.msgpack",
];

/// `Accept` for a one-shot request: MessagePack first, JSON still welcome.
pub const ACCEPT_JSON: &str = "application/msgpack, application/json;q=0.9";

/// `Accept` for a streamed request: MessagePack frames first, SSE still
/// welcome.
pub const ACCEPT_STREAM: &str = "application/msgpack, text/event-stream;q=0.9";

/// The largest single streamed value buffered while it arrives, matching the
/// SSE decoder's bound on one event.
pub const MAX_FRAME: usize = crate::sse::MAX_EVENT;

#[derive(Debug, thiserror::Error)]
pub enum MsgPackError {
    #[error("a MessagePack value could not be encoded")]
    Encode(#[source] rmp_serde::encode::Error),
    #[error("a MessagePack value is malformed")]
    Decode(#[source] rmp_serde::decode::Error),
    #[error("{0} bytes follow the MessagePack value")]
    Trailing(usize),
    #[error("a streamed MessagePack value exceeds {MAX_FRAME} bytes")]
    TooLarge,
}

/// Whether a `Content-Type` value names MessagePack.
pub fn is_msgpack(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or("").trim();
    MEDIA_TYPES.iter().any(|t| t.eq_ignore_ascii_case(essence))
}

/// Whether a reply's headers say its body is MessagePack.
pub fn is_msgpack_reply(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_msgpack)
}

/// Encode a JSON value as MessagePack.
pub fn encode(value: &Value) -> Result<Vec<u8>, MsgPackError> {
    rmp_serde::to_vec(value).map_err(MsgPackError::Encode)
}

/// Decode exactly one MessagePack value as JSON.
pub fn decode(bytes: &[u8]) -> Result<Value, MsgPackError> {
    let mut de = rmp_serde::Deserializer::new(bytes);
    let value = serde::Deserialize::deserialize(&mut de).map_err(MsgPackError::Decode)?;
    let rest = de.into_inner();
    if rest.is_empty() {
        Ok(value)
    } else {
        Err(MsgPackError::Trailing(rest.len()))
    }
}

/// Whether decoding failed only because the value is not complete yet.
fn incomplete(error: &rmp_serde::decode::Error) -> bool {
    use rmp_serde::decode::Error;
    matches!(error, Error::InvalidMarkerRead(io) | Error::InvalidDataRead(io)
        if io.kind() == std::io::ErrorKind::UnexpectedEof)
}

/// Splits a stream of concatenated MessagePack values, arriving in pieces
/// split anywhere, into whole values. A value is held until it is complete,
/// and never past [`MAX_FRAME`] bytes.
#[derive(Default)]
pub struct Frames {
    buffer: Vec<u8>,
}

impl Frames {
    /// Feed the next bytes, appending every value they complete to `values`.
    /// Values completed before a decoding error stay in `values`.
    pub fn feed_into(&mut self, bytes: &[u8], values: &mut Vec<Value>) -> Result<(), MsgPackError> {
        self.buffer.extend_from_slice(bytes);
        let mut start = 0;
        let result = loop {
            let rest = &self.buffer[start..];
            if rest.is_empty() {
                break Ok(());
            }
            let mut de = rmp_serde::Deserializer::new(rest);
            match serde::Deserialize::deserialize(&mut de) {
                Ok(value) => {
                    start += rest.len() - de.into_inner().len();
                    values.push(value);
                }
                Err(error) if incomplete(&error) => {
                    break if rest.len() > MAX_FRAME {
                        Err(MsgPackError::TooLarge)
                    } else {
                        Ok(())
                    };
                }
                Err(error) => break Err(MsgPackError::Decode(error)),
            }
        };
        self.buffer.drain(..start);
        result
    }

    /// Whether part of a value is still waiting for the rest of it.
    pub fn is_partial(&self) -> bool {
        !self.buffer.is_empty()
    }
}

/// The provider endpoints (by base URL) that answered in MessagePack, so
/// they are sent MessagePack request bodies too. Kept for the gateway's
/// lifetime only: a restarted gateway asks again.
pub struct Endpoints(LazyLock<Mutex<HashSet<String>>>);

/// The endpoints this process learned.
pub static ENDPOINTS: Endpoints = Endpoints(LazyLock::new(Default::default));

impl Endpoints {
    fn with<T>(&self, f: impl FnOnce(&mut HashSet<String>) -> T) -> T {
        // A panic while holding the lock leaves a plain set behind: still usable.
        let mut set = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        f(&mut set)
    }

    /// Whether `endpoint` is known to read MessagePack bodies.
    pub fn speaks(&self, endpoint: &str) -> bool {
        self.with(|set| set.contains(endpoint))
    }

    /// Record how `endpoint` answered a request that preferred MessagePack:
    /// it is remembered while it answers in MessagePack, forgotten as soon as
    /// it answers in anything else.
    pub fn answered(&self, endpoint: &str, msgpack: bool) {
        self.with(|set| {
            if msgpack {
                if !set.contains(endpoint) {
                    tracing::debug!(endpoint, "provider speaks MessagePack");
                    set.insert(endpoint.to_owned());
                }
            } else if set.remove(endpoint) {
                tracing::debug!(endpoint, "provider no longer speaks MessagePack");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn content_types_are_recognised_case_and_parameters_aside() {
        assert!(is_msgpack("application/msgpack"));
        assert!(is_msgpack("Application/X-MsgPack; charset=binary"));
        assert!(is_msgpack("application/vnd.msgpack"));
        assert!(!is_msgpack("application/json"));
        assert!(!is_msgpack("text/event-stream"));
        assert!(!is_msgpack(""));
    }

    #[test]
    fn values_round_trip_and_trailing_bytes_are_refused() {
        let value = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}],
            "stream": true, "n": -3, "t": 0.5, "none": null});
        let bytes = encode(&value).unwrap();
        assert_eq!(decode(&bytes).unwrap(), value);
        let mut extra = bytes.clone();
        extra.push(0xc0);
        assert!(matches!(decode(&extra), Err(MsgPackError::Trailing(1))));
        assert!(matches!(decode(&[0xc1]), Err(MsgPackError::Decode(_))));
    }

    #[test]
    fn a_stream_split_anywhere_yields_each_value_once() {
        let events = [
            json!({"choices": [{"delta": {"content": "Hel"}}]}),
            json!({"choices": [{"delta": {"content": "lo ✓"}}]}),
            json!("[DONE]"),
        ];
        let stream: Vec<u8> = events.iter().flat_map(|e| encode(e).unwrap()).collect();
        for size in [1, 2, 3, 7, stream.len()] {
            let mut frames = Frames::default();
            let mut values = vec![];
            for chunk in stream.chunks(size) {
                frames.feed_into(chunk, &mut values).unwrap();
            }
            assert_eq!(values, events, "chunk size {size}");
            assert!(!frames.is_partial());
        }
    }

    #[test]
    fn values_before_a_malformed_one_are_kept() {
        let mut bytes = encode(&json!({"a": 1})).unwrap();
        bytes.push(0xc1); // never used by MessagePack
        let mut frames = Frames::default();
        let mut values = vec![];
        assert!(matches!(
            frames.feed_into(&bytes, &mut values),
            Err(MsgPackError::Decode(_))
        ));
        assert_eq!(values, [json!({"a": 1})]);
    }

    #[test]
    fn a_partial_value_is_bounded() {
        // A str32 header announcing more than MAX_FRAME bytes, then filler.
        let mut bytes = vec![0xdb];
        bytes.extend_from_slice(&u32::MAX.to_be_bytes());
        let mut frames = Frames::default();
        let mut values = vec![];
        frames.feed_into(&bytes, &mut values).unwrap();
        assert!(frames.is_partial());
        let filler = vec![b'a'; MAX_FRAME];
        assert!(matches!(
            frames.feed_into(&filler, &mut values),
            Err(MsgPackError::TooLarge)
        ));
    }

    #[test]
    fn endpoints_are_learned_and_forgotten() {
        let endpoints = Endpoints(LazyLock::new(Default::default));
        assert!(!endpoints.speaks("http://127.0.0.1:1/v1"));
        endpoints.answered("http://127.0.0.1:1/v1", true);
        assert!(endpoints.speaks("http://127.0.0.1:1/v1"));
        assert!(!endpoints.speaks("http://127.0.0.1:2/v1"));
        endpoints.answered("http://127.0.0.1:1/v1", false);
        assert!(!endpoints.speaks("http://127.0.0.1:1/v1"));
    }
}
