//! Thread annotations, lightweight summaries, cursor pagination filters and
//! fork provenance contracts (GW-008, GW-009, RUN-005).
use crate::{CodingBackend, Id, Mode, ModelKey, RunState, Thread};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Longest conversation title, in bytes.
pub const MAX_THREAD_TITLE_LEN: usize = 512;
/// Most tags a single conversation may carry (GW-009).
pub const MAX_THREAD_TAGS: usize = 32;
/// Longest single tag, in bytes (GW-009).
pub const MAX_THREAD_TAG_LEN: usize = 64;
/// Longest group identifier, in bytes (GW-009).
pub const MAX_THREAD_GROUP_LEN: usize = 128;
/// Default page size for [`crate::Command::ListThreads`] when `limit` is 0.
pub const DEFAULT_THREAD_LIST_LIMIT: u32 = 50;
/// Maximum page size for [`crate::Command::ListThreads`] (GW-008).
pub const MAX_THREAD_LIST_LIMIT: u32 = 200;

/// Three-state update for an optional field sent over MessagePack or JSON:
/// leave unchanged, clear to `None`, or set to a new value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Clearable<T> {
    #[default]
    Unchanged,
    Clear,
    Set(T),
}

/// User-managed metadata on a conversation (GW-009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadAnnotations {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starred: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
}

impl ThreadAnnotations {
    /// True when every annotation holds its default value, allowing legacy-compatible
    /// omission on the wire and in snapshots.
    pub fn is_empty(&self) -> bool {
        !self.archived && !self.starred && self.tags.is_empty() && self.group_id.is_none()
    }
}

/// Why an annotation or title update failed validation (GW-009).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ThreadAnnotationError {
    #[error("thread title must be 1–{max} bytes")]
    InvalidTitle { max: usize },
    #[error("thread may have at most {max} tags")]
    TooManyTags { max: usize },
    #[error("thread tag must be 1–{max} bytes without control characters")]
    InvalidTag { max: usize },
    #[error("thread group id must be 1–{max} bytes without control characters")]
    InvalidGroupId { max: usize },
}

/// Validate a conversation title.
pub fn validate_title(title: &str) -> Result<(), ThreadAnnotationError> {
    if title.trim().is_empty() || title.len() > MAX_THREAD_TITLE_LEN {
        return Err(ThreadAnnotationError::InvalidTitle {
            max: MAX_THREAD_TITLE_LEN,
        });
    }
    Ok(())
}

/// Validate, trim and deduplicate conversation tags (preserving first-seen order).
pub fn validate_tags(raw: &[String]) -> Result<Vec<String>, ThreadAnnotationError> {
    if raw.len() > MAX_THREAD_TAGS {
        return Err(ThreadAnnotationError::TooManyTags {
            max: MAX_THREAD_TAGS,
        });
    }
    let mut seen = BTreeSet::new();
    let mut clean = Vec::with_capacity(raw.len());
    for entry in raw {
        let tag = entry.trim();
        if tag.is_empty() || tag.len() > MAX_THREAD_TAG_LEN || tag.chars().any(char::is_control) {
            return Err(ThreadAnnotationError::InvalidTag {
                max: MAX_THREAD_TAG_LEN,
            });
        }
        if seen.insert(tag.to_owned()) {
            clean.push(tag.to_owned());
        }
    }
    Ok(clean)
}

/// Validate and trim an optional conversation group identifier.
pub fn validate_group_id(raw: Option<&str>) -> Result<Option<String>, ThreadAnnotationError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_THREAD_GROUP_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err(ThreadAnnotationError::InvalidGroupId {
            max: MAX_THREAD_GROUP_LEN,
        });
    }
    Ok(Some(trimmed.to_owned()))
}

/// Filter criteria for [`crate::Command::ListThreads`] (GW-008, GW-009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadListFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starred: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Id>,
}

/// Lightweight conversation metadata returned by [`crate::Command::ListThreads`]
/// without full message transcripts so listing thousands of threads stays small
/// (GW-008, GW-009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Id>,
    pub title: String,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelKey>,
    #[serde(default)]
    pub backend: CodingBackend,
    pub state: RunState,
    pub message_count: usize,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "ThreadAnnotations::is_empty")]
    pub annotations: ThreadAnnotations,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "forked_from_serde"
    )]
    pub forked_from: Option<(Id, Option<Id>)>,
}

impl ThreadSummary {
    /// Build a lightweight summary from a full [`Thread`].
    pub fn from_thread(thread: &Thread) -> Self {
        Self {
            id: thread.id,
            project: thread.project,
            parent: thread.parent,
            title: thread.title.clone(),
            mode: thread.mode,
            model: thread.model.clone(),
            backend: thread.backend,
            state: thread.state.clone(),
            message_count: thread.messages.len(),
            created_at: thread.created_at,
            updated_at: thread.effective_updated_at(),
            annotations: thread.annotations.clone(),
            forked_from: thread.forked_from,
        }
    }
}

/// One cursor-paginated page of [`ThreadSummary`] records (GW-008, GW-009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadPage {
    pub items: Vec<ThreadSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub total: usize,
}

/// Serde adapter for `Option<(Id, Option<Id>)>` that encodes as a struct so
/// both MessagePack and TOML (which forbids `None` inside arrays/tuples) can
/// serialize a forked thread without losing the `(Id, Option<Id>)` Rust API,
/// while still decoding tuple representations cleanly.
pub(crate) mod forked_from_serde {
    use crate::Id;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct WireFork {
        thread: Id,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<Id>,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum DecodedFork {
        Map(WireFork),
        Tuple((Id, Option<Id>)),
    }

    pub fn serialize<S>(value: &Option<(Id, Option<Id>)>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some((thread, message)) => Some(WireFork {
                thread: *thread,
                message: *message,
            })
            .serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<(Id, Option<Id>)>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let decoded = Option::<DecodedFork>::deserialize(deserializer)?;
        Ok(decoded.map(|entry| match entry {
            DecodedFork::Map(wire) => (wire.thread, wire.message),
            DecodedFork::Tuple(pair) => pair,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CodingBackend, Message, Role};

    #[test]
    fn legacy_thread_without_annotations_or_fork_deserializes_with_defaults() {
        // GW-009 / RUN-005 backward compatibility for stored snapshots & frames.
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        thread.messages.push(Message::new(
            Role::User,
            "hi".into(),
            1234,
            CodingBackend::Native,
        ));

        // MessagePack round-trip when default fields are omitted.
        let msgpack_bytes = rmp_serde::to_vec_named(&thread).unwrap();
        let decoded: Thread = rmp_serde::from_slice(&msgpack_bytes).unwrap();
        assert_eq!(decoded.annotations, ThreadAnnotations::default());
        assert_eq!(decoded.forked_from, None);
        assert_eq!(decoded.created_at, 0);
        assert_eq!(decoded.updated_at, 0);
        assert_eq!(decoded.effective_updated_at(), 1234);

        // Strip new fields from a TOML value to simulate a pre-GW-009 snapshot.
        let mut table = toml::Value::try_from(&thread).unwrap();
        let map = table.as_table_mut().unwrap();
        for key in ["annotations", "forked_from", "created_at", "updated_at"] {
            map.remove(key);
        }
        let reopened: Thread = table.try_into().unwrap();
        assert_eq!(reopened.id, thread.id);
        assert_eq!(reopened.annotations, ThreadAnnotations::default());
        assert_eq!(reopened.forked_from, None);
    }

    #[test]
    fn forked_from_round_trips_in_msgpack_and_toml_including_none_cutoff() {
        // RUN-005: both full-thread fork (None) and message-cutoff fork (Some).
        let source = Id::new_v4();
        let cutoff = Id::new_v4();
        for fork in [Some((source, None)), Some((source, Some(cutoff)))] {
            let mut thread = Thread::new("Forked".into(), Mode::Code);
            thread.forked_from = fork;

            let msgpack = rmp_serde::to_vec_named(&thread).unwrap();
            let from_msgpack: Thread = rmp_serde::from_slice(&msgpack).unwrap();
            assert_eq!(from_msgpack.forked_from, fork);

            let toml_text = toml::to_string_pretty(&thread).unwrap();
            let from_toml: Thread = toml::from_str(&toml_text).unwrap();
            assert_eq!(from_toml.forked_from, fork);
        }
    }

    #[test]
    fn annotation_validation_enforces_tag_and_group_bounds() {
        // GW-009: bounded tag count, tag length, control chars, group id, title.
        assert!(matches!(
            validate_title("   "),
            Err(ThreadAnnotationError::InvalidTitle { .. })
        ));
        assert!(matches!(
            validate_title(&"a".repeat(MAX_THREAD_TITLE_LEN + 1)),
            Err(ThreadAnnotationError::InvalidTitle { .. })
        ));
        assert!(validate_title("Valid title").is_ok());

        let too_many: Vec<String> = (0..=MAX_THREAD_TAGS).map(|i| format!("t{i}")).collect();
        assert!(matches!(
            validate_tags(&too_many),
            Err(ThreadAnnotationError::TooManyTags { .. })
        ));

        assert!(matches!(
            validate_tags(&["".into()]),
            Err(ThreadAnnotationError::InvalidTag { .. })
        ));
        assert!(matches!(
            validate_tags(&["a".repeat(MAX_THREAD_TAG_LEN + 1)]),
            Err(ThreadAnnotationError::InvalidTag { .. })
        ));
        assert!(matches!(
            validate_tags(&["bad\ntag".into()]),
            Err(ThreadAnnotationError::InvalidTag { .. })
        ));

        let deduped = validate_tags(&[" alpha ".into(), "beta".into(), "alpha".into()]).unwrap();
        assert_eq!(deduped, vec!["alpha", "beta"]);

        assert!(matches!(
            validate_group_id(Some("   ")),
            Err(ThreadAnnotationError::InvalidGroupId { .. })
        ));
        assert!(matches!(
            validate_group_id(Some(&"g".repeat(MAX_THREAD_GROUP_LEN + 1))),
            Err(ThreadAnnotationError::InvalidGroupId { .. })
        ));
        assert!(matches!(
            validate_group_id(Some("grp\0x")),
            Err(ThreadAnnotationError::InvalidGroupId { .. })
        ));
        assert_eq!(
            validate_group_id(Some("  sprint-1  ")).unwrap(),
            Some("sprint-1".into())
        );
        assert_eq!(validate_group_id(None).unwrap(), None);
    }

    #[test]
    fn run_state_cancelling_is_active() {
        assert!(!RunState::Idle.is_active());
        assert!(RunState::Running.is_active());
        assert!(RunState::Cancelling.is_active());
        assert!(!RunState::Complete.is_active());
        assert!(!RunState::Failed.is_active());
        assert!(!RunState::Cancelled.is_active());
    }

    #[test]
    fn clearable_group_id_round_trips_all_three_states() {
        let thread = Id::new_v4();
        let cases = [
            Clearable::Unchanged,
            Clearable::Clear,
            Clearable::Set("sprint-4".into()),
        ];
        for group_id in cases {
            let cmd = crate::Command::UpdateThreadAnnotations {
                thread,
                title: None,
                archived: None,
                starred: None,
                tags: None,
                group_id: group_id.clone(),
            };
            let named = rmp_serde::to_vec_named(&cmd).unwrap();
            let decoded_named: crate::Command = rmp_serde::from_slice(&named).unwrap();
            assert_eq!(
                decoded_named, cmd,
                "named msgpack mismatch for {group_id:?}"
            );

            let positional = rmp_serde::to_vec(&cmd).unwrap();
            let decoded_pos: crate::Command = rmp_serde::from_slice(&positional).unwrap();
            assert_eq!(
                decoded_pos, cmd,
                "positional msgpack mismatch for {group_id:?}"
            );

            let json = serde_json::to_string(&cmd).unwrap();
            let decoded_json: crate::Command = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded_json, cmd, "json mismatch for {group_id:?}");
        }
    }
}
