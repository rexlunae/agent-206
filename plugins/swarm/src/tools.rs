#![forbid(unsafe_code)]
//! Tool argument parsing and JSON output formatting for `agent206.swarm`.

use crate::{
    board::{
        ReadQuery, StatusUpdate, init_board, list_boards, post_message, read_messages, status,
    },
    error::SwarmError,
    host::StateHost,
    model::{
        MAX_ROLE_BYTES, MemberSpec, validate_member_name, validate_mention_target,
        validate_non_empty_text,
    },
};
use a206_extension_sdk::{Args, Value, bool_arg, int_arg, string_arg};
use serde::Serialize;

pub fn swarm_init(host: &mut impl StateHost, args: &Args) -> Result<String, SwarmError> {
    let board = required_string(args, "board")?;
    let title = required_string(args, "title")?;
    let goal = required_string(args, "goal")?;
    let members = parse_members_arg(args)?;
    let reset = bool_arg(args, "reset")
        .map_err(SwarmError::Argument)?
        .unwrap_or(false);
    let outcome = init_board(host, board, title, goal, members, reset)?;
    encode_json(&outcome)
}

pub fn swarm_post(host: &mut impl StateHost, args: &Args) -> Result<String, SwarmError> {
    let board = required_string(args, "board")?;
    let author = required_string(args, "author")?;
    let text = required_string(args, "text")?;
    let mentions = parse_mentions_arg(args)?;
    let outcome = post_message(host, board, author, text, mentions)?;
    encode_json(&outcome)
}

pub fn swarm_read(host: &mut impl StateHost, args: &Args) -> Result<String, SwarmError> {
    let board = required_string(args, "board")?;
    let since = match int_arg(args, "since").map_err(SwarmError::Argument)? {
        None => None,
        Some(value) if value < 0 => {
            return Err(SwarmError::Invalid {
                field: "since",
                reason: "must be a non-negative integer",
            });
        }
        Some(value) => Some(u64::try_from(value).unwrap_or(0)),
    };
    let seqs = parse_seqs_arg(args)?;
    let limit = match int_arg(args, "limit").map_err(SwarmError::Argument)? {
        None => None,
        Some(value) if value <= 0 => {
            return Err(SwarmError::Invalid {
                field: "limit",
                reason: "must be a positive integer",
            });
        }
        Some(value) => Some(usize::try_from(value).unwrap_or(usize::MAX)),
    };
    let mention = string_arg(args, "mention").map_err(SwarmError::Argument)?;
    let outcome = read_messages(
        host,
        board,
        ReadQuery {
            since,
            seqs,
            limit,
            mention,
        },
    )?;
    encode_json(&outcome)
}

pub fn swarm_status(host: &mut impl StateHost, args: &Args) -> Result<String, SwarmError> {
    let board = required_string(args, "board")?;
    let limit = match int_arg(args, "limit").map_err(SwarmError::Argument)? {
        None => None,
        Some(value) if value <= 0 => {
            return Err(SwarmError::Invalid {
                field: "limit",
                reason: "must be a positive integer",
            });
        }
        Some(value) => Some(usize::try_from(value).unwrap_or(usize::MAX)),
    };
    let update = StatusUpdate {
        member: string_arg(args, "member").map_err(SwarmError::Argument)?,
        state: string_arg(args, "state").map_err(SwarmError::Argument)?,
        summary: string_arg(args, "summary").map_err(SwarmError::Argument)?,
        task_id: string_arg(args, "task_id").map_err(SwarmError::Argument)?,
        task_status: string_arg(args, "task_status").map_err(SwarmError::Argument)?,
        cursor: string_arg(args, "cursor").map_err(SwarmError::Argument)?,
        limit,
    };
    let outcome = status(host, board, update)?;
    encode_json(&outcome)
}

pub fn swarm_list(host: &mut impl StateHost) -> Result<String, SwarmError> {
    let outcome = list_boards(host)?;
    encode_json(&outcome)
}

fn required_string<'a>(args: &'a Args, name: &'static str) -> Result<&'a str, SwarmError> {
    string_arg(args, name)
        .map_err(SwarmError::Argument)?
        .ok_or(SwarmError::Missing(name))
}

fn parse_members_arg(args: &Args) -> Result<Vec<MemberSpec>, SwarmError> {
    let list = match args.get("members") {
        None | Some(Value::Nil) => return Ok(Vec::new()),
        Some(Value::List(items)) => items,
        Some(_) => {
            return Err(SwarmError::Invalid {
                field: "members",
                reason: "must be an array",
            });
        }
    };
    let mut specs = Vec::with_capacity(list.len());
    for item in list {
        match item {
            Value::Str(name) => {
                let valid = validate_member_name("members", name)?;
                specs.push(MemberSpec {
                    name: valid.to_string(),
                    role: None,
                });
            }
            Value::Map(map) => {
                for key in map.keys() {
                    if key != "name" && key != "role" {
                        return Err(SwarmError::Invalid {
                            field: "members",
                            reason: "member objects may only contain `name` and `role`",
                        });
                    }
                }
                let name = match map.get("name") {
                    Some(Value::Str(name)) => validate_member_name("members", name)?,
                    _ => {
                        return Err(SwarmError::Invalid {
                            field: "members",
                            reason: "member objects require a string `name`",
                        });
                    }
                };
                let role = match map.get("role") {
                    None | Some(Value::Nil) => None,
                    Some(Value::Str(role)) => {
                        Some(validate_non_empty_text("role", role, MAX_ROLE_BYTES)?)
                    }
                    Some(_) => {
                        return Err(SwarmError::Invalid {
                            field: "members",
                            reason: "member `role` must be a string",
                        });
                    }
                };
                specs.push(MemberSpec {
                    name: name.to_string(),
                    role,
                });
            }
            _ => {
                return Err(SwarmError::Invalid {
                    field: "members",
                    reason: "entries must be member name strings or {name, role} objects",
                });
            }
        }
    }
    Ok(specs)
}

fn parse_mentions_arg(args: &Args) -> Result<Vec<String>, SwarmError> {
    let list = match args.get("mentions") {
        None | Some(Value::Nil) => return Ok(Vec::new()),
        Some(Value::List(items)) => items,
        Some(_) => {
            return Err(SwarmError::Invalid {
                field: "mentions",
                reason: "must be an array of strings",
            });
        }
    };
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let Some(raw) = item.as_str() else {
            return Err(SwarmError::Invalid {
                field: "mentions",
                reason: "entries must be strings",
            });
        };
        let target = validate_mention_target("mentions", raw)?;
        out.push(target.to_string());
    }
    Ok(out)
}

fn parse_seqs_arg(args: &Args) -> Result<Option<Vec<u64>>, SwarmError> {
    let list = match args.get("seqs") {
        None | Some(Value::Nil) => return Ok(None),
        Some(Value::List(items)) => items,
        Some(_) => {
            return Err(SwarmError::Invalid {
                field: "seqs",
                reason: "must be an array of positive integers",
            });
        }
    };
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        match item {
            Value::Int(value) if *value > 0 => {
                out.push(u64::try_from(*value).unwrap_or(0));
            }
            _ => {
                return Err(SwarmError::Invalid {
                    field: "seqs",
                    reason: "entries must be positive integers",
                });
            }
        }
    }
    Ok(Some(out))
}

fn encode_json<T: Serialize>(value: &T) -> Result<String, SwarmError> {
    serde_json::to_string_pretty(value).map_err(SwarmError::FormatOutput)
}
