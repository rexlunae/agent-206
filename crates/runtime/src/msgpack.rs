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
    #[error("a streamed MessagePack value uses the reserved marker 0xc1")]
    Marker,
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

/// The size of one MessagePack item's header and payload, and how many
/// items it contains (array elements, map keys and values), from the bytes
/// at its start; `None` until enough of its header has arrived.
fn item(bytes: &[u8]) -> Option<Result<(u64, u64), MsgPackError>> {
    let marker = *bytes.first()?;
    // The big-endian length in the `width` bytes after the marker.
    let length = |width: usize| -> Option<u64> {
        let field = bytes.get(1..1 + width)?;
        Some(field.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b)))
    };
    // A payload of that length, after `extra` more header bytes (an ext's
    // type).
    let sized = |width: usize, extra: u64| -> Option<Result<(u64, u64), MsgPackError>> {
        let n = length(width)?;
        Some(Ok((1 + width as u64 + extra + n, 0)))
    };
    let counted = |width: usize, per: u64| -> Option<Result<(u64, u64), MsgPackError>> {
        let n = length(width)?;
        Some(Ok((1 + width as u64, n * per)))
    };
    let fixed = |payload: u64| Some(Ok((1 + payload, 0)));
    match marker {
        0x00..=0x7f | 0xe0..=0xff | 0xc0 | 0xc2 | 0xc3 => fixed(0),
        0x80..=0x8f => Some(Ok((1, 2 * u64::from(marker & 0x0f)))),
        0x90..=0x9f => Some(Ok((1, u64::from(marker & 0x0f)))),
        0xa0..=0xbf => fixed(u64::from(marker & 0x1f)),
        0xc1 => Some(Err(MsgPackError::Marker)),
        0xc4 | 0xd9 => sized(1, 0),
        0xc5 | 0xda => sized(2, 0),
        0xc6 | 0xdb => sized(4, 0),
        0xc7 => sized(1, 1),
        0xc8 => sized(2, 1),
        0xc9 => sized(4, 1),
        0xca => fixed(4),
        0xcb => fixed(8),
        0xcc | 0xd0 => fixed(1),
        0xcd | 0xd1 => fixed(2),
        0xce | 0xd2 => fixed(4),
        0xcf | 0xd3 => fixed(8),
        0xd4 => fixed(2),
        0xd5 => fixed(3),
        0xd6 => fixed(5),
        0xd7 => fixed(9),
        0xd8 => fixed(17),
        0xdc => counted(2, 1),
        0xdd => counted(4, 1),
        0xde => counted(2, 2),
        0xdf => counted(4, 2),
    }
}

/// Splits a stream of concatenated MessagePack values, arriving in pieces
/// split anywhere, into whole values. Each value's extent is found by
/// walking its item headers as bytes arrive, without decoding, so a value
/// is decoded once, when it is complete, and never past [`MAX_FRAME`] bytes
/// however the reads fall.
#[derive(Default)]
pub struct Frames {
    buffer: Vec<u8>,
    /// How far into `buffer` the current value's items have been walked.
    scanned: usize,
    /// Items of the current value still to walk; 0 before it starts.
    pending: u64,
}

impl Frames {
    /// Feed the next bytes, appending every value they complete to `values`.
    /// Values completed before a decoding error stay in `values`.
    pub fn feed_into(&mut self, bytes: &[u8], values: &mut Vec<Value>) -> Result<(), MsgPackError> {
        self.buffer.extend_from_slice(bytes);
        let mut start = 0;
        let result = loop {
            if self.pending == 0 {
                if start + self.scanned >= self.buffer.len() {
                    break Ok(());
                }
                self.pending = 1;
            }
            let at = start + self.scanned;
            let (size, children) = match item(&self.buffer[at..]) {
                // A header is at most 9 bytes: wait for the rest of it.
                None if self.scanned < MAX_FRAME => break Ok(()),
                None => break Err(MsgPackError::TooLarge),
                Some(Err(error)) => break Err(error),
                Some(Ok(item)) => item,
            };
            let end = (self.scanned as u64).saturating_add(size);
            if end > MAX_FRAME as u64 {
                break Err(MsgPackError::TooLarge);
            }
            // Within MAX_FRAME, so it fits a usize.
            let end = end as usize;
            if start + end > self.buffer.len() {
                break Ok(());
            }
            self.scanned = end;
            self.pending = self.pending - 1 + children;
            if self.pending == 0 {
                let frame = &self.buffer[start..start + end];
                match decode(frame) {
                    Ok(value) => values.push(value),
                    Err(error) => break Err(error),
                }
                start += end;
                self.scanned = 0;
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
            Err(MsgPackError::Marker)
        ));
        assert_eq!(values, [json!({"a": 1})]);
    }

    #[test]
    fn a_value_is_bounded_however_the_reads_fall() {
        // Announcing more than MAX_FRAME is refused before its payload.
        let mut bytes = vec![0xdb];
        bytes.extend_from_slice(&u32::MAX.to_be_bytes());
        let mut values = vec![];
        assert!(matches!(
            Frames::default().feed_into(&bytes, &mut values),
            Err(MsgPackError::TooLarge)
        ));
        // A whole value one byte over the bound, arriving at once or in
        // pieces, is refused; one at the bound is read.
        let header = 1 + 4; // str32
        let over = encode(&json!("a".repeat(MAX_FRAME - header + 1))).unwrap();
        let at = encode(&json!("a".repeat(MAX_FRAME - header))).unwrap();
        assert_eq!(at.len(), MAX_FRAME);
        for size in [over.len(), 4096] {
            let mut frames = Frames::default();
            let result = over
                .chunks(size)
                .try_for_each(|chunk| frames.feed_into(chunk, &mut values));
            assert!(matches!(result, Err(MsgPackError::TooLarge)), "{size}");
            assert!(values.is_empty());
        }
        // Nested items count toward the bound too.
        let nested = encode(&json!([
            ["a".repeat(MAX_FRAME / 2)],
            ["b".repeat(MAX_FRAME / 2)]
        ]))
        .unwrap();
        assert!(matches!(
            Frames::default().feed_into(&nested, &mut values),
            Err(MsgPackError::TooLarge)
        ));
        for size in [at.len(), 4096] {
            let mut frames = Frames::default();
            for chunk in at.chunks(size) {
                frames.feed_into(chunk, &mut values).unwrap();
            }
            assert_eq!(values.len(), 1);
            values.clear();
        }
    }

    #[test]
    fn every_kind_of_item_is_walked_to_its_end() {
        let value = json!({"map": {"k": [1, -1, -200, 70000, -70000, 5000000000u64, -5000000000i64,
            0.5, 1e300, true, false, null, "", "x".repeat(40), "y".repeat(300), "z".repeat(70000)]},
            "arr": (0..20).collect::<Vec<_>>(),
            "big": (0..70000).map(|i| (i % 7).to_string()).collect::<Vec<_>>()});
        let mut stream = encode(&value).unwrap();
        stream.extend(encode(&json!("[DONE]")).unwrap());
        for size in [1, 13, 4096] {
            let mut frames = Frames::default();
            let mut values = vec![];
            for chunk in stream.chunks(size) {
                frames.feed_into(chunk, &mut values).unwrap();
            }
            assert_eq!(values, [value.clone(), json!("[DONE]")], "{size}");
            assert!(!frames.is_partial());
        }
        // Binary and extension items (never sent by Joshua, and not JSON)
        // are sized from their headers like the rest.
        for raw in [
            vec![0xc4, 2, 0, 0],
            vec![0xc5, 0, 1, 0],
            vec![0xc6, 0, 0, 0, 1, 0],
            vec![0xd4, 1, 0],
            vec![0xd8, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            vec![0xc7, 1, 5, 0],
            vec![0xc8, 0, 1, 5, 0],
            vec![0xc9, 0, 0, 0, 1, 5, 0],
        ] {
            assert!(
                matches!(item(&raw), Some(Ok((size, 0))) if size == raw.len() as u64),
                "{raw:?}"
            );
            assert!(item(&raw[..1]).is_none() || raw[0] == 0xd4 || raw[0] == 0xd8);
        }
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
