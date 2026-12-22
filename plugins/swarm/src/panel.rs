#![forbid(unsafe_code)]
//! Declarative `overview` panel for the swarm extension.
//!
//! Renders active boards, member roster with tone-coded state badges, tracked
//! tasks, recent messages and interactive buttons (`refresh` and
//! `select-<board>`) within [`a206_extension_sdk::MAX_VIEW_NODES`] and
//! [`a206_extension_sdk::MAX_VIEW_DEPTH`].

use crate::{
    board::{load_all_boards, load_panel_prefs, save_panel_prefs},
    error::SwarmError,
    host::StateHost,
    model::{Board, PanelPrefs, TaskStatus, valid_identifier},
};
use a206_extension_sdk::{Field, Node, Tone, UiEvent, View, prefix};

pub const REFRESH_BUTTON: &str = "refresh";
pub const SELECT_PREFIX: &str = "select-";

const MAX_PANEL_BOARDS: usize = 16;
const MAX_PANEL_MEMBERS: usize = 24;
const MAX_PANEL_TASKS: usize = 32;
const MAX_PANEL_MESSAGES: usize = 10;
const MAX_PREVIEW_BYTES: usize = 200;

pub fn select_button_id(board_id: &str) -> String {
    format!("{SELECT_PREFIX}{board_id}")
}

pub fn render_overview(
    host: &mut impl StateHost,
    event: Option<&UiEvent>,
) -> Result<View, SwarmError> {
    let boards = load_all_boards(host)?;
    let mut prefs = load_panel_prefs(host)?;

    if let Some(element) = event.map(|e| e.element.as_str())
        && let Some(target) = element.strip_prefix(SELECT_PREFIX)
        && valid_identifier(target)
        && boards.iter().any(|board| board.id == target)
    {
        prefs = PanelPrefs {
            selected_board: Some(target.to_string()),
            ..prefs
        };
        save_panel_prefs(host, &prefs)?;
    }

    if boards.is_empty() {
        return Ok(View {
            nodes: vec![
                Node::Heading {
                    text: "Swarm board".into(),
                },
                Node::Badge {
                    text: "No active boards".into(),
                    tone: Tone::Neutral,
                },
                Node::Text {
                    text: "No swarm boards exist yet. Call swarm_init to create a shared board."
                        .into(),
                },
                Node::Button {
                    id: REFRESH_BUTTON.into(),
                    label: "Refresh".into(),
                },
            ],
        });
    }

    let selected_index = prefs
        .selected_board
        .as_deref()
        .and_then(|id| boards.iter().position(|board| board.id == id))
        .unwrap_or(0);
    let selected = &boards[selected_index];
    let total_messages: u64 = boards.iter().map(|b| b.head_seq).sum();

    let mut nodes = vec![
        Node::Heading {
            text: "Swarm board".into(),
        },
        Node::Fields {
            rows: vec![
                field("Active boards", boards.len().to_string()),
                field("Selected board", selected.id.clone()),
                field("Total messages", total_messages.to_string()),
            ],
        },
        Node::Button {
            id: REFRESH_BUTTON.into(),
            label: "Refresh".into(),
        },
    ];

    if boards.len() > 1 {
        let mut switcher_nodes = Vec::new();
        for board in boards.iter().take(MAX_PANEL_BOARDS) {
            if board.id == selected.id {
                switcher_nodes.push(Node::Badge {
                    text: format!(
                        "{} (selected) · {} members · #{}",
                        board.id,
                        board.members.len(),
                        board.head_seq
                    ),
                    tone: Tone::Accent,
                });
            } else {
                switcher_nodes.push(Node::Button {
                    id: select_button_id(&board.id),
                    label: format!(
                        "Switch to {} ({} members, #{})",
                        board.id,
                        board.members.len(),
                        board.head_seq
                    ),
                });
            }
        }
        if boards.len() > MAX_PANEL_BOARDS {
            switcher_nodes.push(Node::Text {
                text: format!(
                    "Showing {MAX_PANEL_BOARDS} of {} boards. Call swarm_list for all boards.",
                    boards.len()
                ),
            });
        }
        nodes.push(Node::Section {
            title: Some("Boards".into()),
            nodes: switcher_nodes,
        });
    }

    nodes.push(render_board_section(selected));

    Ok(View { nodes })
}

fn render_board_section(board: &Board) -> Node {
    let done_tasks = board
        .tasks
        .values()
        .filter(|task| task.status == TaskStatus::Done)
        .count();
    let messages_summary = if board.head_seq == 0 {
        "0".to_string()
    } else if board.dropped_count == 0 {
        format!("{} (oldest #{})", board.head_seq, board.oldest_seq())
    } else if board.messages.is_empty() {
        format!(
            "{} (0 retained, {} evicted)",
            board.head_seq, board.dropped_count
        )
    } else {
        format!(
            "{} ({} retained, oldest #{}, {} evicted)",
            board.head_seq,
            board.messages.len(),
            board.oldest_seq(),
            board.dropped_count
        )
    };
    let tasks_summary = if board.tasks.is_empty() {
        "0".to_string()
    } else {
        format!("{done_tasks}/{} done", board.tasks.len())
    };

    let section_nodes = vec![
        Node::Fields {
            rows: vec![
                field("Goal", board.goal.clone()),
                field("Messages", messages_summary),
                field("Members", board.members.len().to_string()),
                field("Tasks", tasks_summary),
            ],
        },
        render_roster_section(board),
        render_tasks_section(board),
        render_messages_section(board),
    ];

    Node::Section {
        title: Some(format!("{} ({})", board.title, board.id)),
        nodes: section_nodes,
    }
}

fn render_roster_section(board: &Board) -> Node {
    if board.members.is_empty() {
        return Node::Section {
            title: Some("Roster".into()),
            nodes: vec![Node::Text {
                text: "No members registered yet.".into(),
            }],
        };
    }

    let mut nodes = Vec::new();
    let mut rows = Vec::new();
    for member in board.members.values().take(MAX_PANEL_MEMBERS) {
        let badge_text = match &member.role {
            Some(role) => format!("{} ({role}): {}", member.name, member.state.as_str()),
            None => format!("{}: {}", member.name, member.state.as_str()),
        };
        nodes.push(Node::Badge {
            text: badge_text,
            tone: member.state.tone(),
        });

        let mut parts = vec![member.state.as_str().to_string()];
        if let Some(role) = &member.role {
            parts.push(role.clone());
        }
        if let Some(summary) = &member.summary {
            parts.push(single_line_preview(summary, MAX_PREVIEW_BYTES));
        }
        if let Some(seq) = member.last_seq {
            parts.push(format!("last #{seq}"));
        }
        rows.push(field(&member.name, parts.join(" · ")));
    }
    nodes.push(Node::Fields { rows });
    if board.members.len() > MAX_PANEL_MEMBERS {
        nodes.push(Node::Text {
            text: format!(
                "Showing {MAX_PANEL_MEMBERS} of {} members.",
                board.members.len()
            ),
        });
    }
    Node::Section {
        title: Some("Roster".into()),
        nodes,
    }
}

fn render_tasks_section(board: &Board) -> Node {
    if board.tasks.is_empty() {
        return Node::Section {
            title: Some("Tasks".into()),
            nodes: vec![Node::Text {
                text: "No tasks tracked yet.".into(),
            }],
        };
    }

    let mut pending = 0usize;
    let mut in_progress = 0usize;
    let mut done = 0usize;
    let mut blocked = 0usize;
    for task in board.tasks.values() {
        match task.status {
            TaskStatus::Pending => pending += 1,
            TaskStatus::InProgress => in_progress += 1,
            TaskStatus::Done => done += 1,
            TaskStatus::Blocked => blocked += 1,
        }
    }

    let mut nodes = Vec::new();
    if in_progress > 0 {
        nodes.push(Node::Badge {
            text: format!("{in_progress} in_progress"),
            tone: Tone::Accent,
        });
    }
    if blocked > 0 {
        nodes.push(Node::Badge {
            text: format!("{blocked} blocked"),
            tone: Tone::Danger,
        });
    }
    if pending > 0 {
        nodes.push(Node::Badge {
            text: format!("{pending} pending"),
            tone: Tone::Neutral,
        });
    }
    if done > 0 {
        nodes.push(Node::Badge {
            text: format!("{done} done"),
            tone: Tone::Success,
        });
    }

    let rows: Vec<Field> = board
        .tasks
        .values()
        .take(MAX_PANEL_TASKS)
        .map(|task| {
            let mut parts = vec![format!("[{}]", task.status.as_str())];
            if let Some(owner) = &task.owner {
                parts.push(format!("owner: {owner}"));
            }
            if let Some(summary) = &task.summary {
                parts.push(single_line_preview(summary, MAX_PREVIEW_BYTES));
            }
            field(&task.id, parts.join(" · "))
        })
        .collect();
    nodes.push(Node::Fields { rows });

    if board.tasks.len() > MAX_PANEL_TASKS {
        nodes.push(Node::Text {
            text: format!("Showing {MAX_PANEL_TASKS} of {} tasks.", board.tasks.len()),
        });
    }

    Node::Section {
        title: Some("Tasks".into()),
        nodes,
    }
}

fn render_messages_section(board: &Board) -> Node {
    if board.messages.is_empty() {
        let mut nodes = vec![Node::Text {
            text: "No messages posted yet.".into(),
        }];
        if board.dropped_count > 0 {
            nodes.push(Node::Badge {
                text: format!("{} earlier messages cleared", board.dropped_count),
                tone: Tone::Warning,
            });
        }
        return Node::Section {
            title: Some("Recent messages".into()),
            nodes,
        };
    }

    let start = board.messages.len().saturating_sub(MAX_PANEL_MESSAGES);
    let items: Vec<String> = board
        .messages
        .iter()
        .skip(start)
        .map(|message| {
            let preview = single_line_preview(&message.text, MAX_PREVIEW_BYTES);
            format!("#{} {}: {}", message.seq, message.author, preview)
        })
        .collect();

    let mut nodes = vec![Node::List { items }];
    if board.dropped_count > 0 {
        nodes.push(Node::Badge {
            text: format!(
                "{} older messages evicted (oldest retained #{})",
                board.dropped_count,
                board.oldest_seq()
            ),
            tone: Tone::Warning,
        });
    }
    Node::Section {
        title: Some("Recent messages".into()),
        nodes,
    }
}

fn field(label: impl Into<String>, value: String) -> Field {
    Field {
        label: label.into(),
        value,
    }
}

fn single_line_preview(text: &str, max_bytes: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.len() <= max_bytes {
        return collapsed;
    }
    let cut = prefix(&collapsed, max_bytes.saturating_sub(1));
    format!("{cut}…")
}
