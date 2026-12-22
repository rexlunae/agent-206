#![forbid(unsafe_code)]
//! Swarm board persistence and domain operations over [`StateHost`].

use crate::{
    error::SwarmError,
    host::StateHost,
    model::{
        Board, DEFAULT_READ_LIMIT, INDEX_KEY, MAX_BOARD_MESSAGE_BYTES, MAX_BOARDS,
        MAX_MEMBERS_PER_BOARD, MAX_MESSAGES_PER_BOARD, MAX_READ_LIMIT, MAX_READ_OUTPUT_BYTES,
        MAX_SEQS_FILTER, MAX_TASKS_PER_BOARD, MemberInfo, MemberSpec, MemberState, Message,
        PANEL_PREFS_KEY, PanelPrefs, SCHEMA_VERSION, SwarmIndex, TaskInfo, TaskStatus, board_key,
        merge_mentions, validate_board_id, validate_member_name, validate_mention_target,
        validate_message_text, validate_non_empty_text, validate_task_id,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

fn load_state<T>(host: &mut impl StateHost, key: &str) -> Result<Option<T>, SwarmError>
where
    T: for<'de> Deserialize<'de>,
{
    let Some(bytes) = host.state_get(key)? else {
        return Ok(None);
    };
    let decoded = rmp_serde::from_slice(&bytes).map_err(|source| SwarmError::CorruptState {
        key: key.to_string(),
        source,
    })?;
    Ok(Some(decoded))
}

fn save_state<T: Serialize>(
    host: &mut impl StateHost,
    key: &str,
    value: &T,
) -> Result<(), SwarmError> {
    let bytes = rmp_serde::to_vec_named(value).map_err(|source| SwarmError::EncodeState {
        key: key.to_string(),
        source,
    })?;
    host.state_put(key, Some(&bytes))?;
    Ok(())
}

fn load_index_with_presence(host: &mut impl StateHost) -> Result<(bool, SwarmIndex), SwarmError> {
    match load_state::<SwarmIndex>(host, INDEX_KEY)? {
        None => Ok((false, SwarmIndex::default())),
        Some(index) if index.version == SCHEMA_VERSION => Ok((true, index)),
        Some(index) => Err(SwarmError::UnsupportedSchema {
            key: INDEX_KEY.to_string(),
            version: index.version,
        }),
    }
}

pub fn load_index(host: &mut impl StateHost) -> Result<SwarmIndex, SwarmError> {
    Ok(load_index_with_presence(host)?.1)
}

fn save_index(host: &mut impl StateHost, index: &SwarmIndex) -> Result<(), SwarmError> {
    save_state(host, INDEX_KEY, index)
}

pub fn load_panel_prefs(host: &mut impl StateHost) -> Result<PanelPrefs, SwarmError> {
    match load_state::<PanelPrefs>(host, PANEL_PREFS_KEY)? {
        None => Ok(PanelPrefs::default()),
        Some(prefs) if prefs.version == SCHEMA_VERSION => Ok(prefs),
        Some(prefs) => Err(SwarmError::UnsupportedSchema {
            key: PANEL_PREFS_KEY.to_string(),
            version: prefs.version,
        }),
    }
}

pub fn save_panel_prefs(host: &mut impl StateHost, prefs: &PanelPrefs) -> Result<(), SwarmError> {
    save_state(host, PANEL_PREFS_KEY, prefs)
}

pub fn load_board(host: &mut impl StateHost, board_id: &str) -> Result<Option<Board>, SwarmError> {
    let key = board_key(board_id);
    match load_state::<Board>(host, &key)? {
        None => Ok(None),
        Some(board) if board.version == SCHEMA_VERSION => Ok(Some(board)),
        Some(board) => Err(SwarmError::UnsupportedSchema {
            key,
            version: board.version,
        }),
    }
}

fn require_board(host: &mut impl StateHost, board_id: &str) -> Result<Board, SwarmError> {
    validate_board_id(board_id)?;
    load_board(host, board_id)?.ok_or_else(|| SwarmError::BoardNotFound(board_id.to_string()))
}

fn save_board(host: &mut impl StateHost, board: &Board) -> Result<(), SwarmError> {
    save_state(host, &board_key(&board.id), board)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InitOutcome {
    pub board: String,
    pub title: String,
    pub goal: String,
    pub created: bool,
    pub reset: bool,
    pub head_seq: u64,
    pub member_count: usize,
    pub members: Vec<MemberInfo>,
}

pub fn init_board(
    host: &mut impl StateHost,
    board_id: &str,
    title: &str,
    goal: &str,
    members: Vec<MemberSpec>,
    reset: bool,
) -> Result<InitOutcome, SwarmError> {
    let board_id = validate_board_id(board_id)?;
    let title = validate_non_empty_text("title", title, crate::model::MAX_TITLE_BYTES)?;
    let goal = validate_non_empty_text("goal", goal, crate::model::MAX_GOAL_BYTES)?;

    let (had_index, mut index) = load_index_with_presence(host)?;
    let existing = load_board(host, board_id)?;
    let created = existing.is_none();

    if created && !index.boards.iter().any(|id| id == board_id) && index.boards.len() >= MAX_BOARDS
    {
        return Err(SwarmError::LimitExceeded {
            what: "boards",
            max: MAX_BOARDS,
        });
    }

    let mut board = match existing {
        Some(mut current) if !reset => {
            current.title = title.clone();
            current.goal = goal.clone();
            current
        }
        Some(mut current) => {
            current.reset(title.clone(), goal.clone());
            current
        }
        None => Board::new(board_id.to_string(), title.clone(), goal.clone()),
    };

    for spec in members {
        if let Some(member) = board.members.get_mut(&spec.name) {
            if spec.role.is_some() {
                member.role = spec.role;
            }
        } else {
            if board.members.len() >= MAX_MEMBERS_PER_BOARD {
                return Err(SwarmError::LimitExceeded {
                    what: "members per board",
                    max: MAX_MEMBERS_PER_BOARD,
                });
            }
            board
                .members
                .insert(spec.name.clone(), MemberInfo::new(spec.name, spec.role));
        }
    }

    if !index.boards.iter().any(|id| id == board_id) {
        let previous_index = index.clone();
        index.boards.push(board_id.to_string());
        index.boards.sort();
        // Write the index first and roll it back if writing the board hits
        // the storage quota so a failed creation never leaves an unlisted
        // board readable by ID.
        save_index(host, &index)?;
        if let Err(err) = save_board(host, &board) {
            // Best-effort rollback: restoring the strictly smaller previous
            // index (or deleting a newly created index) cannot exceed the
            // quota that just accepted the larger index, and any rollback
            // error is secondary to the primary write failure returned below.
            let rollback = if had_index {
                save_index(host, &previous_index)
            } else {
                host.state_put(INDEX_KEY, None).map_err(SwarmError::Host)
            };
            drop(rollback);
            return Err(err);
        }
    } else {
        save_board(host, &board)?;
    }

    Ok(InitOutcome {
        board: board.id,
        title: board.title,
        goal: board.goal,
        created,
        reset: !created && reset,
        head_seq: board.head_seq,
        member_count: board.members.len(),
        members: board.members.into_values().collect(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostOutcome {
    pub board: String,
    pub seq: u64,
    pub author: String,
    pub mentions: Vec<String>,
    pub oldest_seq: u64,
    pub dropped_count: u64,
    pub retained_count: usize,
}

pub fn post_message(
    host: &mut impl StateHost,
    board_id: &str,
    author: &str,
    text: &str,
    explicit_mentions: Vec<String>,
) -> Result<PostOutcome, SwarmError> {
    let author = validate_member_name("author", author)?;
    let text = validate_message_text(text)?;
    let mentions = merge_mentions(explicit_mentions, &text)?;

    let mut board = require_board(host, board_id)?;

    if !board.members.contains_key(author) {
        if board.members.len() >= MAX_MEMBERS_PER_BOARD {
            return Err(SwarmError::LimitExceeded {
                what: "members per board",
                max: MAX_MEMBERS_PER_BOARD,
            });
        }
        board.members.insert(
            author.to_string(),
            MemberInfo::new(author.to_string(), None),
        );
    }

    let seq = board
        .head_seq
        .checked_add(1)
        .ok_or(SwarmError::LimitExceeded {
            what: "message sequence",
            max: usize::MAX,
        })?;
    board.head_seq = seq;

    if let Some(member) = board.members.get_mut(author) {
        member.last_seq = Some(seq);
    }

    board.messages.push_back(Message {
        seq,
        author: author.to_string(),
        text,
        mentions: mentions.clone(),
    });

    enforce_retention(&mut board);
    save_board(host, &board)?;

    Ok(PostOutcome {
        board: board.id.clone(),
        seq,
        author: author.to_string(),
        mentions,
        oldest_seq: board.oldest_seq(),
        dropped_count: board.dropped_count,
        retained_count: board.messages.len(),
    })
}

fn enforce_retention(board: &mut Board) {
    while board.messages.len() > MAX_MESSAGES_PER_BOARD {
        board.messages.pop_front();
        board.dropped_count = board.dropped_count.saturating_add(1);
    }
    while board.messages.len() > 1 && board.retained_message_bytes() > MAX_BOARD_MESSAGE_BYTES {
        board.messages.pop_front();
        board.dropped_count = board.dropped_count.saturating_add(1);
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReadQuery<'a> {
    pub since: Option<u64>,
    pub seqs: Option<Vec<u64>>,
    pub limit: Option<usize>,
    pub mention: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadOutcome {
    pub board: String,
    pub head_seq: u64,
    pub oldest_seq: u64,
    pub dropped_count: u64,
    pub gap: bool,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_since: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remaining_seqs: Vec<u64>,
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadPageMode {
    Since,
    Seqs,
    Tail,
}

fn page_read_outcome(
    board: &Board,
    oldest_seq: u64,
    gap: bool,
    matched: &[Message],
    limit: usize,
    mode: ReadPageMode,
) -> Result<ReadOutcome, SwarmError> {
    let max_count = matched.len().min(limit);
    let build = |count: usize| {
        let (messages, truncated, next_since, remaining_seqs) = match mode {
            ReadPageMode::Since => {
                let messages = matched[..count].to_vec();
                let truncated = count < matched.len();
                let next_since = if truncated {
                    messages.last().map(|msg| msg.seq)
                } else {
                    None
                };
                (messages, truncated, next_since, Vec::new())
            }
            ReadPageMode::Seqs => {
                let messages = matched[..count].to_vec();
                let truncated = count < matched.len();
                let remaining_seqs = if truncated {
                    matched[count..].iter().map(|msg| msg.seq).collect()
                } else {
                    Vec::new()
                };
                (messages, truncated, None, remaining_seqs)
            }
            ReadPageMode::Tail => {
                let start = matched.len().saturating_sub(count);
                (matched[start..].to_vec(), start > 0, None, Vec::new())
            }
        };
        ReadOutcome {
            board: board.id.clone(),
            head_seq: board.head_seq,
            oldest_seq,
            dropped_count: board.dropped_count,
            gap,
            truncated,
            next_since,
            remaining_seqs,
            messages,
        }
    };

    let full = build(max_count);
    let full_bytes = serde_json::to_string_pretty(&full)
        .map_err(SwarmError::FormatOutput)?
        .len();
    if full_bytes <= MAX_READ_OUTPUT_BYTES || max_count <= 1 {
        return Ok(full);
    }

    let mut low = 1usize;
    let mut high = max_count - 1;
    let mut best = build(1);
    while low <= high {
        let mid = low + (high - low) / 2;
        let probe = build(mid);
        let bytes = serde_json::to_string_pretty(&probe)
            .map_err(SwarmError::FormatOutput)?
            .len();
        if bytes <= MAX_READ_OUTPUT_BYTES {
            best = probe;
            low = mid + 1;
        } else if mid == 1 {
            break;
        } else {
            high = mid - 1;
        }
    }
    Ok(best)
}

pub fn read_messages(
    host: &mut impl StateHost,
    board_id: &str,
    query: ReadQuery<'_>,
) -> Result<ReadOutcome, SwarmError> {
    if query.since.is_some() && query.seqs.is_some() {
        return Err(SwarmError::SinceAndSeqs);
    }
    let limit = match query.limit {
        None => DEFAULT_READ_LIMIT,
        Some(0) => {
            return Err(SwarmError::Invalid {
                field: "limit",
                reason: "must be at least 1",
            });
        }
        Some(n) => n.min(MAX_READ_LIMIT),
    };
    let mention = match query.mention {
        None => None,
        Some(raw) => Some(validate_mention_target("mention", raw)?),
    };
    if let Some(seqs) = &query.seqs {
        if seqs.len() > MAX_SEQS_FILTER {
            return Err(SwarmError::LimitExceeded {
                what: "seqs filter entries",
                max: MAX_SEQS_FILTER,
            });
        }
        if seqs.contains(&0) {
            return Err(SwarmError::Invalid {
                field: "seqs",
                reason: "sequence numbers must be positive integers",
            });
        }
    }

    let board = require_board(host, board_id)?;
    let oldest_seq = board.oldest_seq();
    let first_available = board.first_available_seq();

    let (gap, matched, mode) = if let Some(seqs) = query.seqs {
        let wanted: BTreeSet<u64> = seqs.into_iter().collect();
        let gap =
            first_available > 1 && wanted.iter().any(|&seq| seq >= 1 && seq < first_available);
        let matched: Vec<Message> = board
            .messages
            .iter()
            .filter(|msg| {
                wanted.contains(&msg.seq)
                    && mention.is_none_or(|target| msg.matches_mention(target))
            })
            .cloned()
            .collect();
        (gap, matched, ReadPageMode::Seqs)
    } else if let Some(since) = query.since {
        let gap = first_available > 1 && since < first_available - 1;
        let matched: Vec<Message> = board
            .messages
            .iter()
            .filter(|msg| {
                msg.seq > since && mention.is_none_or(|target| msg.matches_mention(target))
            })
            .cloned()
            .collect();
        (gap, matched, ReadPageMode::Since)
    } else {
        let matched: Vec<Message> = board
            .messages
            .iter()
            .filter(|msg| mention.is_none_or(|target| msg.matches_mention(target)))
            .cloned()
            .collect();
        (false, matched, ReadPageMode::Tail)
    };

    page_read_outcome(&board, oldest_seq, gap, &matched, limit, mode)
}

#[derive(Debug, Clone, Default)]
pub struct StatusUpdate<'a> {
    pub member: Option<&'a str>,
    pub state: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub task_status: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusOutcome {
    pub board: String,
    pub title: String,
    pub goal: String,
    pub head_seq: u64,
    pub oldest_seq: u64,
    pub dropped_count: u64,
    pub members: Vec<MemberInfo>,
    pub tasks: Vec<TaskInfo>,
}

pub fn status(
    host: &mut impl StateHost,
    board_id: &str,
    update: StatusUpdate<'_>,
) -> Result<StatusOutcome, SwarmError> {
    if update.state.is_some() && update.member.is_none() {
        return Err(SwarmError::Invalid {
            field: "state",
            reason: "requires `member`",
        });
    }
    if update.task_status.is_some() && update.task_id.is_none() {
        return Err(SwarmError::Invalid {
            field: "task_status",
            reason: "requires `task_id`",
        });
    }
    if update.summary.is_some() && update.member.is_none() && update.task_id.is_none() {
        return Err(SwarmError::Invalid {
            field: "summary",
            reason: "requires `member` or `task_id`",
        });
    }

    let member_name = match update.member {
        Some(name) => Some(validate_member_name("member", name)?),
        None => None,
    };
    let member_state = match update.state {
        Some(raw) => Some(MemberState::parse(raw)?),
        None => None,
    };
    let task_id = match update.task_id {
        Some(id) => Some(validate_task_id(id)?),
        None => None,
    };
    let task_status = match update.task_status {
        Some(raw) => Some(TaskStatus::parse(raw)?),
        None => None,
    };
    let summary = match update.summary {
        Some(raw) => Some(validate_non_empty_text(
            "summary",
            raw,
            crate::model::MAX_SUMMARY_BYTES,
        )?),
        None => None,
    };

    let mut board = require_board(host, board_id)?;
    let mut mutated = false;

    if let Some(name) = member_name {
        if !board.members.contains_key(name) {
            if board.members.len() >= MAX_MEMBERS_PER_BOARD {
                return Err(SwarmError::LimitExceeded {
                    what: "members per board",
                    max: MAX_MEMBERS_PER_BOARD,
                });
            }
            board
                .members
                .insert(name.to_string(), MemberInfo::new(name.to_string(), None));
            mutated = true;
        }
        if let Some(entry) = board.members.get_mut(name) {
            if let Some(state) = member_state {
                entry.state = state;
                mutated = true;
            }
            if task_id.is_none()
                && let Some(text) = summary.clone()
            {
                entry.summary = Some(text);
                mutated = true;
            }
        }
    }

    if let Some(id) = task_id {
        if !board.tasks.contains_key(id) {
            if board.tasks.len() >= MAX_TASKS_PER_BOARD {
                return Err(SwarmError::LimitExceeded {
                    what: "tasks per board",
                    max: MAX_TASKS_PER_BOARD,
                });
            }
            board.tasks.insert(
                id.to_string(),
                TaskInfo {
                    id: id.to_string(),
                    status: task_status.unwrap_or(TaskStatus::Pending),
                    owner: member_name.map(str::to_owned),
                    summary: summary.clone(),
                },
            );
            mutated = true;
        } else if let Some(task) = board.tasks.get_mut(id) {
            if let Some(status) = task_status {
                task.status = status;
                mutated = true;
            }
            if let Some(owner) = member_name {
                task.owner = Some(owner.to_string());
                mutated = true;
            }
            if let Some(text) = summary {
                task.summary = Some(text);
                mutated = true;
            }
        }
    }

    if mutated {
        save_board(host, &board)?;
    }

    Ok(StatusOutcome {
        board: board.id.clone(),
        title: board.title.clone(),
        goal: board.goal.clone(),
        head_seq: board.head_seq,
        oldest_seq: board.oldest_seq(),
        dropped_count: board.dropped_count,
        members: board.members.into_values().collect(),
        tasks: board.tasks.into_values().collect(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoardSummary {
    pub board: String,
    pub title: String,
    pub goal: String,
    pub member_count: usize,
    pub task_count: usize,
    pub head_seq: u64,
    pub oldest_seq: u64,
    pub dropped_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListOutcome {
    pub boards: Vec<BoardSummary>,
}

pub fn list_boards(host: &mut impl StateHost) -> Result<ListOutcome, SwarmError> {
    let index = load_index(host)?;
    let mut boards = Vec::with_capacity(index.boards.len());
    for id in &index.boards {
        if let Some(board) = load_board(host, id)? {
            boards.push(BoardSummary {
                board: board.id.clone(),
                title: board.title.clone(),
                goal: board.goal.clone(),
                member_count: board.members.len(),
                task_count: board.tasks.len(),
                head_seq: board.head_seq,
                oldest_seq: board.oldest_seq(),
                dropped_count: board.dropped_count,
            });
        }
    }
    Ok(ListOutcome { boards })
}

pub fn load_all_boards(host: &mut impl StateHost) -> Result<Vec<Board>, SwarmError> {
    let index = load_index(host)?;
    let mut boards = Vec::with_capacity(index.boards.len());
    for id in &index.boards {
        if let Some(board) = load_board(host, id)? {
            boards.push(board);
        }
    }
    Ok(boards)
}
