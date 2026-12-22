#![forbid(unsafe_code)]
//! Versioned MessagePack state models, validation and mention parsing for the
//! swarm message board extension.

use crate::error::SwarmError;
use a206_extension_sdk::Tone;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Schema version stored in persisted MessagePack state.
pub const SCHEMA_VERSION: u32 = 1;

/// State keys (all conform to host key rules: `[A-Za-z0-9._-]{1,128}`).
pub const INDEX_KEY: &str = "index";
pub const PANEL_PREFS_KEY: &str = "panel.prefs";

/// Structural bounds keeping extension state well within the host's 64-entry /
/// 256 KiB state quota and panel node limits.
pub const MAX_BOARDS: usize = 32;
pub const MAX_MEMBERS_PER_BOARD: usize = 64;
pub const MAX_TASKS_PER_BOARD: usize = 128;
pub const MAX_MESSAGES_PER_BOARD: usize = 200;
/// Cap retained message bytes per board so even 8 KiB messages cannot exhaust
/// the host's 256 KiB state quota on a single board.
pub const MAX_BOARD_MESSAGE_BYTES: usize = 128 * 1024;
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024;
pub const MAX_TITLE_BYTES: usize = 160;
pub const MAX_GOAL_BYTES: usize = 1024;
pub const MAX_SUMMARY_BYTES: usize = 512;
pub const MAX_ROLE_BYTES: usize = 160;
pub const MAX_MENTIONS_PER_MESSAGE: usize = 32;
pub const DEFAULT_READ_LIMIT: usize = 20;
pub const MAX_READ_LIMIT: usize = 50;
/// Maximum combined member and task entries returned in one `swarm_status`
/// query page.
pub const MAX_STATUS_LIMIT: usize = MAX_MEMBERS_PER_BOARD + MAX_TASKS_PER_BOARD;
/// Maximum serialized JSON byte length for a `swarm_read` response, staying
/// safely under the gateway's 64 KiB tool output limit while fitting any
/// single max-size message even under worst-case JSON escaping.
pub const MAX_READ_OUTPUT_BYTES: usize = 56 * 1024;
/// Maximum serialized JSON byte length for a `swarm_status` response, staying
/// safely under the gateway's 64 KiB tool output limit while fitting any
/// single max-size member or task even under worst-case JSON escaping.
pub const MAX_STATUS_OUTPUT_BYTES: usize = MAX_READ_OUTPUT_BYTES;
pub const MAX_SEQS_FILTER: usize = 50;
pub const MAX_IDENTIFIER_LEN: usize = 24;

pub fn board_key(id: &str) -> String {
    format!("board.{id}")
}

/// Validates `[a-z0-9][a-z0-9_-]{0,23}`.
pub fn valid_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=MAX_IDENTIFIER_LEN).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

pub fn validate_board_id(value: &str) -> Result<&str, SwarmError> {
    if valid_identifier(value) {
        Ok(value)
    } else {
        Err(SwarmError::Invalid {
            field: "board",
            reason: "must match [a-z0-9][a-z0-9_-]{0,23}",
        })
    }
}

pub fn validate_member_name<'a>(
    field: &'static str,
    value: &'a str,
) -> Result<&'a str, SwarmError> {
    if value == "all" {
        return Err(SwarmError::Invalid {
            field,
            reason: "`all` is reserved for broadcast mentions",
        });
    }
    if valid_identifier(value) {
        Ok(value)
    } else {
        Err(SwarmError::Invalid {
            field,
            reason: "must match [a-z0-9][a-z0-9_-]{0,23}",
        })
    }
}

pub fn validate_task_id(value: &str) -> Result<&str, SwarmError> {
    if valid_identifier(value) {
        Ok(value)
    } else {
        Err(SwarmError::Invalid {
            field: "task_id",
            reason: "must match [a-z0-9][a-z0-9_-]{0,23}",
        })
    }
}

pub fn validate_mention_target<'a>(
    field: &'static str,
    raw: &'a str,
) -> Result<&'a str, SwarmError> {
    let target = raw.strip_prefix('@').unwrap_or(raw);
    if target == "all" || valid_identifier(target) {
        Ok(target)
    } else {
        Err(SwarmError::Invalid {
            field,
            reason: "must be `all` or match [a-z0-9][a-z0-9_-]{0,23}",
        })
    }
}

pub fn validate_non_empty_text(
    field: &'static str,
    raw: &str,
    max_bytes: usize,
) -> Result<String, SwarmError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SwarmError::Empty { field });
    }
    if trimmed.len() > max_bytes {
        return Err(SwarmError::TooLong {
            field,
            max: max_bytes,
            actual: trimmed.len(),
        });
    }
    Ok(trimmed.to_string())
}

pub fn validate_message_text(raw: &str) -> Result<String, SwarmError> {
    if raw.trim().is_empty() {
        return Err(SwarmError::Empty { field: "text" });
    }
    if raw.len() > MAX_MESSAGE_BYTES {
        return Err(SwarmError::TooLong {
            field: "text",
            max: MAX_MESSAGE_BYTES,
            actual: raw.len(),
        });
    }
    Ok(raw.to_string())
}

fn is_mention_boundary_blocker(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '-'
}

fn is_mention_target_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// Extract `@name` and `@all` mentions from `text`, preserving first-seen
/// order and deduplicating. Email-like forms (`user@domain`, `josé@domain`)
/// are ignored.
pub fn extract_mentions(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut seen = BTreeSet::new();
    let mut mentions = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        // `b'@'` is ASCII so `i` is always a UTF-8 char boundary.
        if bytes[i] == b'@'
            && !text[..i]
                .chars()
                .next_back()
                .is_some_and(is_mention_boundary_blocker)
        {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && is_mention_target_byte(bytes[end]) {
                end += 1;
            }
            let followed_by_blocker = text[end..]
                .chars()
                .next()
                .is_some_and(is_mention_boundary_blocker);
            if end > start && !followed_by_blocker {
                let candidate = &text[start..end];
                if (candidate == "all" || valid_identifier(candidate))
                    && seen.insert(candidate.to_string())
                {
                    mentions.push(candidate.to_string());
                    if mentions.len() >= MAX_MENTIONS_PER_MESSAGE {
                        break;
                    }
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    mentions
}

/// Merge explicit mentions with auto-extracted mentions from `text`.
pub fn merge_mentions(explicit: Vec<String>, text: &str) -> Result<Vec<String>, SwarmError> {
    if explicit.len() > MAX_MENTIONS_PER_MESSAGE {
        return Err(SwarmError::LimitExceeded {
            what: "mentions per message",
            max: MAX_MENTIONS_PER_MESSAGE,
        });
    }
    let mut seen = BTreeSet::new();
    let mut merged = Vec::new();
    for target in explicit {
        if seen.insert(target.clone()) {
            merged.push(target);
        }
    }
    for target in extract_mentions(text) {
        if merged.len() >= MAX_MENTIONS_PER_MESSAGE {
            break;
        }
        if seen.insert(target.clone()) {
            merged.push(target);
        }
    }
    Ok(merged)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmIndex {
    pub version: u32,
    pub boards: Vec<String>,
}

impl Default for SwarmIndex {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            boards: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelPrefs {
    pub version: u32,
    pub selected_board: Option<String>,
}

impl Default for PanelPrefs {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            selected_board: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberState {
    Working,
    Waiting,
    Done,
    Blocked,
    #[default]
    Idle,
}

impl MemberState {
    pub fn parse(raw: &str) -> Result<Self, SwarmError> {
        match raw {
            "working" => Ok(Self::Working),
            "waiting" => Ok(Self::Waiting),
            "done" => Ok(Self::Done),
            "blocked" => Ok(Self::Blocked),
            "idle" => Ok(Self::Idle),
            _ => Err(SwarmError::Invalid {
                field: "state",
                reason: "must be one of: working, waiting, done, blocked, idle",
            }),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Idle => "idle",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            Self::Working => Tone::Accent,
            Self::Waiting => Tone::Warning,
            Self::Done => Tone::Success,
            Self::Blocked => Tone::Danger,
            Self::Idle => Tone::Neutral,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub state: MemberState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seq: Option<u64>,
}

impl MemberInfo {
    pub fn new(name: String, role: Option<String>) -> Self {
        Self {
            name,
            role,
            state: MemberState::Idle,
            summary: None,
            last_seq: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Pending,
    InProgress,
    Done,
    Blocked,
}

impl TaskStatus {
    pub fn parse(raw: &str) -> Result<Self, SwarmError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "in_progress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            "blocked" => Ok(Self::Blocked),
            _ => Err(SwarmError::Invalid {
                field: "task_status",
                reason: "must be one of: pending, in_progress, done, blocked",
            }),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub id: String,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub seq: u64,
    pub author: String,
    pub text: String,
    pub mentions: Vec<String>,
}

impl Message {
    pub fn byte_weight(&self) -> usize {
        self.author.len()
            + self.text.len()
            + self.mentions.iter().map(String::len).sum::<usize>()
            + 32
    }

    pub fn matches_mention(&self, target: &str) -> bool {
        if target == "all" {
            self.mentions.iter().any(|m| m == "all")
        } else {
            self.mentions.iter().any(|m| m == target || m == "all")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub version: u32,
    pub id: String,
    pub title: String,
    pub goal: String,
    pub head_seq: u64,
    pub dropped_count: u64,
    pub members: BTreeMap<String, MemberInfo>,
    pub tasks: BTreeMap<String, TaskInfo>,
    pub messages: VecDeque<Message>,
}

impl Board {
    pub fn new(id: String, title: String, goal: String) -> Self {
        Self {
            version: SCHEMA_VERSION,
            id,
            title,
            goal,
            head_seq: 0,
            dropped_count: 0,
            members: BTreeMap::new(),
            tasks: BTreeMap::new(),
            messages: VecDeque::new(),
        }
    }

    /// Resets the board's metadata, roster, tasks and retained messages while
    /// keeping `head_seq` monotonic so existing cursors and exact sequence
    /// lookups never collide with post-reset posts.
    pub fn reset(&mut self, title: String, goal: String) {
        self.title = title;
        self.goal = goal;
        self.dropped_count = self.head_seq;
        self.members.clear();
        self.tasks.clear();
        self.messages.clear();
    }

    /// Oldest retained sequence number, or `0` when the board has no messages.
    pub fn oldest_seq(&self) -> u64 {
        self.messages.front().map_or(0, |message| message.seq)
    }

    /// Lowest sequence number not yet evicted or cleared by a reset.
    /// When messages are retained this is `oldest_seq`; when the board is
    /// empty it is `head_seq + 1` so cleared history is reported as a gap.
    pub fn first_available_seq(&self) -> u64 {
        self.messages
            .front()
            .map_or(self.head_seq.saturating_add(1), |message| message.seq)
    }

    pub fn retained_message_bytes(&self) -> usize {
        self.messages.iter().map(Message::byte_weight).sum()
    }
}

/// Input specification for one member passed to `swarm_init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberSpec {
    pub name: String,
    pub role: Option<String>,
}
