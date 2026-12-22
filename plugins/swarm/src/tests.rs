#![forbid(unsafe_code)]

use crate::{
    board::{
        ReadQuery, StatusOutcome, StatusQueryOutcome, StatusUpdate, StatusUpdateOutcome,
        init_board, list_boards, post_message, read_messages, status,
    },
    error::SwarmError,
    host::StateHost,
    model::{
        Board, INDEX_KEY, MAX_BOARD_MESSAGE_BYTES, MAX_BOARDS, MAX_MEMBERS_PER_BOARD,
        MAX_MESSAGE_BYTES, MAX_MESSAGES_PER_BOARD, MAX_READ_OUTPUT_BYTES, MAX_ROLE_BYTES,
        MAX_STATUS_OUTPUT_BYTES, MAX_SUMMARY_BYTES, MAX_TASKS_PER_BOARD, MemberSpec, MemberState,
        SCHEMA_VERSION, TaskStatus, board_key, extract_mentions, valid_identifier,
    },
    panel::{REFRESH_BUTTON, render_overview, select_button_id},
    tools,
};
use a206_extension_sdk::{Args, HostErrorCode, HostFailure, Node, Tone, UiEvent, Value};
use std::collections::BTreeMap;

/// In-memory `StateHost` mirroring the gateway's key validation and optional
/// state quota.
struct MemHost {
    store: BTreeMap<String, Vec<u8>>,
    puts: usize,
    max_bytes: Option<usize>,
}

impl MemHost {
    fn new() -> Self {
        Self {
            store: BTreeMap::new(),
            puts: 0,
            max_bytes: Some(256 * 1024),
        }
    }

    fn total_bytes(&self) -> usize {
        self.store.iter().map(|(k, v)| k.len() + v.len()).sum()
    }
}

impl StateHost for MemHost {
    fn state_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, HostFailure> {
        check_host_key(key)?;
        Ok(self.store.get(key).cloned())
    }

    fn state_put(&mut self, key: &str, value: Option<&[u8]>) -> Result<(), HostFailure> {
        check_host_key(key)?;
        self.puts += 1;
        match value {
            None => {
                self.store.remove(key);
                Ok(())
            }
            Some(bytes) => {
                if let Some(limit) = self.max_bytes {
                    let existing = self.store.get(key).map_or(0, |old| key.len() + old.len());
                    let next_total = self.total_bytes() - existing + key.len() + bytes.len();
                    if next_total > limit
                        || (self.store.len() >= 64 && !self.store.contains_key(key))
                    {
                        return Err(HostFailure {
                            code: HostErrorCode::Budget,
                            message: "extension state quota is full".into(),
                        });
                    }
                }
                self.store.insert(key.to_string(), bytes.to_vec());
                Ok(())
            }
        }
    }
}

fn check_host_key(key: &str) -> Result<(), HostFailure> {
    let ok = (1..=128).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(HostFailure {
            code: HostErrorCode::Invalid,
            message: format!("invalid state key `{key}`"),
        })
    }
}

fn args(pairs: &[(&str, Value)]) -> Args {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

fn unwrap_snapshot(outcome: StatusOutcome) -> StatusQueryOutcome {
    match outcome {
        StatusOutcome::Snapshot(snapshot) => snapshot,
        StatusOutcome::Updated(updated) => {
            panic!("expected status snapshot, got update acknowledgement: {updated:?}")
        }
    }
}

fn unwrap_updated(outcome: StatusOutcome) -> StatusUpdateOutcome {
    match outcome {
        StatusOutcome::Updated(updated) => updated,
        StatusOutcome::Snapshot(snapshot) => {
            panic!("expected status update acknowledgement, got snapshot: {snapshot:?}")
        }
    }
}

fn has_node(nodes: &[Node], pred: &impl Fn(&Node) -> bool) -> bool {
    nodes.iter().any(|node| {
        pred(node)
            || match node {
                Node::Section { nodes, .. } => has_node(nodes, pred),
                _ => false,
            }
    })
}

#[test]
fn identifier_validation_matches_regex() {
    for good in ["a", "0", "worker-1", "ext_swarm-01", &"a".repeat(24)] {
        assert!(valid_identifier(good), "expected valid: {good}");
    }
    for bad in [
        "",
        "-lead",
        "_lead",
        "Upper",
        "has space",
        "dot.name",
        "slash/name",
        &"a".repeat(25),
    ] {
        assert!(!valid_identifier(bad), "expected invalid: {bad}");
    }
}

#[test]
fn init_validates_fields_and_preserves_or_resets_state() {
    let mut host = MemHost::new();

    // Invalid board id, empty title/goal, reserved member name.
    assert!(matches!(
        init_board(&mut host, "Bad_Id", "Title", "Goal", vec![], false),
        Err(SwarmError::Invalid { field: "board", .. })
    ));
    assert!(matches!(
        init_board(&mut host, "alpha", "   ", "Goal", vec![], false),
        Err(SwarmError::Empty { field: "title" })
    ));
    assert!(matches!(
        init_board(&mut host, "alpha", "Title", "\n\t ", vec![], false),
        Err(SwarmError::Empty { field: "goal" })
    ));
    let bad_member = tools::swarm_init(
        &mut host,
        &args(&[
            ("board", Value::Str("alpha".into())),
            ("title", Value::Str("Alpha".into())),
            ("goal", Value::Str("Ship feature".into())),
            ("members", Value::List(vec![Value::Str("all".into())])),
        ]),
    );
    assert!(matches!(
        bad_member,
        Err(SwarmError::Invalid {
            field: "members",
            ..
        })
    ));

    // Create with mixed string and {name, role} member specs.
    let mut role_obj = BTreeMap::new();
    role_obj.insert("name".to_string(), Value::Str("reviewer".into()));
    role_obj.insert("role".to_string(), Value::Str("code review".into()));
    let created = tools::swarm_init(
        &mut host,
        &args(&[
            ("board", Value::Str("alpha".into())),
            ("title", Value::Str("Alpha Swarm".into())),
            ("goal", Value::Str("Build WASM swarm board".into())),
            (
                "members",
                Value::List(vec![Value::Str("coordinator".into()), Value::Map(role_obj)]),
            ),
        ]),
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&created).unwrap();
    assert_eq!(parsed["created"], true);
    assert_eq!(parsed["reset"], false);
    assert_eq!(parsed["member_count"], 2);

    // Post a message and set a task, then update metadata with reset=false.
    post_message(
        &mut host,
        "alpha",
        "coordinator",
        "kickoff @reviewer",
        vec![],
    )
    .unwrap();
    status(
        &mut host,
        "alpha",
        StatusUpdate {
            member: Some("reviewer"),
            state: Some("working"),
            task_id: Some("task-1"),
            task_status: Some("in_progress"),
            summary: Some("reviewing design"),
            ..Default::default()
        },
    )
    .unwrap();

    let updated = init_board(
        &mut host,
        "alpha",
        "Alpha Swarm v2",
        "Updated objective",
        vec![MemberSpec {
            name: "tester".into(),
            role: Some("qa".into()),
        }],
        false,
    )
    .unwrap();
    assert!(!updated.created);
    assert!(!updated.reset);
    assert_eq!(updated.head_seq, 1);
    assert_eq!(updated.member_count, 3);

    let after_update = read_messages(&mut host, "alpha", ReadQuery::default()).unwrap();
    assert_eq!(after_update.messages.len(), 1);
    assert_eq!(after_update.messages[0].seq, 1);

    // Reset clears messages, tasks and old roster while keeping `head_seq`
    // monotonic so existing cursors do not silently miss post-reset posts.
    let reset = init_board(
        &mut host,
        "alpha",
        "Alpha Fresh",
        "Start over",
        vec![MemberSpec {
            name: "coordinator".into(),
            role: None,
        }],
        true,
    )
    .unwrap();
    assert!(!reset.created);
    assert!(reset.reset);
    assert_eq!(reset.head_seq, 1);
    assert_eq!(reset.member_count, 1);

    let after_reset = unwrap_snapshot(status(&mut host, "alpha", StatusUpdate::default()).unwrap());
    assert!(after_reset.tasks.is_empty());
    assert_eq!(after_reset.members.len(), 1);
    assert_eq!(after_reset.head_seq, 1);
    assert_eq!(after_reset.oldest_seq, 0);
    assert_eq!(after_reset.dropped_count, 1);
    assert!(!after_reset.truncated);
    assert!(after_reset.next_cursor.is_none());
}

#[test]
fn mention_extraction_handles_boundaries_dedup_and_emails() {
    let text = "@coordinator please check with @worker-1, (@worker_2), user@example.com, @all! @worker-1 again @BadCase @-bad @1234567890123456789012345";
    let mentions = extract_mentions(text);
    assert_eq!(
        mentions,
        vec![
            "coordinator".to_string(),
            "worker-1".to_string(),
            "worker_2".to_string(),
            "all".to_string()
        ]
    );
}

#[test]
fn post_enforces_size_bounds_and_monotonic_seq() {
    let mut host = MemHost::new();
    init_board(&mut host, "b1", "Board 1", "Goal", vec![], false).unwrap();

    // Empty message rejected.
    assert!(matches!(
        post_message(&mut host, "b1", "worker-1", "   ", vec![]),
        Err(SwarmError::Empty { field: "text" })
    ));

    // Exact 8 KiB accepted; 8 KiB + 1 rejected.
    let exact = "x".repeat(MAX_MESSAGE_BYTES);
    let posted = post_message(&mut host, "b1", "worker-1", &exact, vec![]).unwrap();
    assert_eq!(posted.seq, 1);

    let over = "x".repeat(MAX_MESSAGE_BYTES + 1);
    assert!(matches!(
        post_message(&mut host, "b1", "worker-1", &over, vec![]),
        Err(SwarmError::TooLong {
            field: "text",
            max: MAX_MESSAGE_BYTES,
            ..
        })
    ));

    // Explicit mentions merged with @mentions in text without duplicates.
    let second = post_message(
        &mut host,
        "b1",
        "worker-2",
        "done, handing off to @worker-1",
        vec!["coordinator".into(), "worker-1".into()],
    )
    .unwrap();
    assert_eq!(second.seq, 2);
    assert_eq!(second.mentions, vec!["coordinator", "worker-1"]);

    // Posting auto-registered both authors with last_seq.
    let roster = unwrap_snapshot(status(&mut host, "b1", StatusUpdate::default()).unwrap());
    assert_eq!(roster.members.len(), 2);
    assert_eq!(roster.members[0].name, "worker-1");
    assert_eq!(roster.members[0].last_seq, Some(1));
    assert_eq!(roster.members[1].name, "worker-2");
    assert_eq!(roster.members[1].last_seq, Some(2));
}

#[test]
fn read_filters_by_since_seqs_limit_and_mention() {
    let mut host = MemHost::new();
    init_board(&mut host, "feed", "Feed", "Test reading", vec![], false).unwrap();

    post_message(&mut host, "feed", "coord", "msg 1 @alice", vec![]).unwrap();
    post_message(&mut host, "feed", "alice", "msg 2 @bob", vec![]).unwrap();
    post_message(&mut host, "feed", "bob", "msg 3 @all broadcast", vec![]).unwrap();
    post_message(&mut host, "feed", "coord", "msg 4 general", vec![]).unwrap();
    post_message(&mut host, "feed", "alice", "msg 5 @alice self", vec![]).unwrap();

    // Default without since returns most recent `limit` in oldest-first order.
    let recent = read_messages(
        &mut host,
        "feed",
        ReadQuery {
            limit: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(recent.head_seq, 5);
    assert_eq!(recent.oldest_seq, 1);
    assert!(!recent.gap);
    assert!(recent.truncated);
    assert_eq!(
        recent.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![4, 5]
    );

    // `since` returns oldest messages strictly after `since`, bounded by `limit`.
    let after = read_messages(
        &mut host,
        "feed",
        ReadQuery {
            since: Some(1),
            limit: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        after.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![2, 3]
    );
    assert!(after.truncated);

    // Exact `seqs` selection returns matching messages in oldest-first order.
    let exact = read_messages(
        &mut host,
        "feed",
        ReadQuery {
            seqs: Some(vec![5, 2, 99]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        exact.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![2, 5]
    );
    assert!(!exact.gap);

    // Mention filter for a member matches direct mention + `@all`.
    let for_alice = read_messages(
        &mut host,
        "feed",
        ReadQuery {
            mention: Some("@alice"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        for_alice.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![1, 3, 5]
    );

    // Mention filter for `all` matches `@all` only.
    let for_all = read_messages(
        &mut host,
        "feed",
        ReadQuery {
            mention: Some("all"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        for_all.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![3]
    );

    // Combining `since` and `seqs` is rejected.
    assert!(matches!(
        read_messages(
            &mut host,
            "feed",
            ReadQuery {
                since: Some(1),
                seqs: Some(vec![2]),
                ..Default::default()
            },
        ),
        Err(SwarmError::SinceAndSeqs)
    ));
}

#[test]
fn ring_buffer_retention_evicts_oldest_and_reports_gaps_honestly() {
    let mut host = MemHost::new();
    init_board(&mut host, "ring", "Ring", "Test retention", vec![], false).unwrap();

    let total = (MAX_MESSAGES_PER_BOARD + 15) as u64;
    for i in 1..=total {
        post_message(&mut host, "ring", "bot", &format!("event #{i}"), vec![]).unwrap();
    }

    // Oldest retained should be 16 (15 dropped).
    let expected_oldest = 16u64;
    let gap_read = read_messages(
        &mut host,
        "ring",
        ReadQuery {
            since: Some(14),
            limit: Some(5),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(gap_read.head_seq, total);
    assert_eq!(gap_read.oldest_seq, expected_oldest);
    assert_eq!(gap_read.dropped_count, 15);
    assert!(gap_read.gap, "since=14 < oldest_seq-1 (15) must report gap");
    assert_eq!(gap_read.messages[0].seq, expected_oldest);

    // since == oldest_seq - 1 has no gap because next message is oldest_seq.
    let exact_edge = read_messages(
        &mut host,
        "ring",
        ReadQuery {
            since: Some(expected_oldest - 1),
            limit: Some(5),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!exact_edge.gap);
    assert_eq!(exact_edge.messages[0].seq, expected_oldest);

    // Requesting an evicted seq via `seqs` reports gap=true.
    let evicted_seq = read_messages(
        &mut host,
        "ring",
        ReadQuery {
            seqs: Some(vec![3, expected_oldest]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(evicted_seq.gap);
    assert_eq!(
        evicted_seq
            .messages
            .iter()
            .map(|m| m.seq)
            .collect::<Vec<_>>(),
        vec![expected_oldest]
    );
}

#[test]
fn large_messages_stay_within_byte_budget_and_host_quota() {
    let mut host = MemHost::new();
    init_board(&mut host, "big", "Large", "Byte budget", vec![], false).unwrap();

    let payload = "a".repeat(MAX_MESSAGE_BYTES);
    for _ in 0..30 {
        post_message(&mut host, "big", "worker", &payload, vec![]).unwrap();
    }

    let read = read_messages(&mut host, "big", ReadQuery::default()).unwrap();
    assert_eq!(read.head_seq, 30);
    assert!(read.dropped_count > 0);
    assert!(read.oldest_seq > 1);
    assert!(host.total_bytes() <= 256 * 1024);

    let board: Board = rmp_serde::from_slice(host.store.get(&board_key("big")).unwrap()).unwrap();
    assert!(board.retained_message_bytes() <= MAX_BOARD_MESSAGE_BYTES);
}

#[test]
fn status_updates_roster_and_tasks_and_read_only_query_does_not_write() {
    let mut host = MemHost::new();
    init_board(&mut host, "ops", "Ops", "Track work", vec![], false).unwrap();

    // Invalid flag combos refused.
    assert!(matches!(
        status(
            &mut host,
            "ops",
            StatusUpdate {
                state: Some("working"),
                ..Default::default()
            },
        ),
        Err(SwarmError::Invalid { field: "state", .. })
    ));
    assert!(matches!(
        status(
            &mut host,
            "ops",
            StatusUpdate {
                task_status: Some("done"),
                ..Default::default()
            },
        ),
        Err(SwarmError::Invalid {
            field: "task_status",
            ..
        })
    ));
    assert!(matches!(
        status(
            &mut host,
            "ops",
            StatusUpdate {
                summary: Some("orphan"),
                ..Default::default()
            },
        ),
        Err(SwarmError::Invalid {
            field: "summary",
            ..
        })
    ));

    // Update member states across all allowed values.
    for (idx, state_name) in ["working", "waiting", "done", "blocked", "idle"]
        .into_iter()
        .enumerate()
    {
        let name = format!("agent-{idx}");
        status(
            &mut host,
            "ops",
            StatusUpdate {
                member: Some(&name),
                state: Some(state_name),
                summary: Some(&format!("currently {state_name}")),
                ..Default::default()
            },
        )
        .unwrap();
    }

    // Update task lifecycle.
    let started = unwrap_updated(
        status(
            &mut host,
            "ops",
            StatusUpdate {
                member: Some("agent-0"),
                task_id: Some("build-wasm"),
                task_status: Some("in_progress"),
                summary: Some("compiling guest"),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    assert!(started.updated);
    assert_eq!(started.member_count, 5);
    assert_eq!(started.task_count, 1);
    assert_eq!(
        started.member.as_ref().map(|m| m.name.as_str()),
        Some("agent-0")
    );
    assert_eq!(
        started.task.as_ref().map(|t| t.status),
        Some(TaskStatus::InProgress)
    );

    let completed = unwrap_updated(
        status(
            &mut host,
            "ops",
            StatusUpdate {
                task_id: Some("build-wasm"),
                task_status: Some("done"),
                summary: Some("compiled and verified"),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    assert!(completed.updated);
    assert!(completed.member.is_none());
    assert_eq!(
        completed.task.as_ref().map(|t| t.status),
        Some(TaskStatus::Done)
    );

    // Pure query must not write state.
    let puts_before = host.puts;
    let queried = unwrap_snapshot(status(&mut host, "ops", StatusUpdate::default()).unwrap());
    assert_eq!(host.puts, puts_before);
    assert_eq!(queried.member_count, 5);
    assert_eq!(queried.task_count, 1);
    assert!(!queried.truncated);
    assert!(queried.next_cursor.is_none());
    assert_eq!(queried.members.len(), 5);
    assert_eq!(queried.members[0].state, MemberState::Working);
    assert_eq!(queried.members[1].state, MemberState::Waiting);
    assert_eq!(queried.members[2].state, MemberState::Done);
    assert_eq!(queried.members[3].state, MemberState::Blocked);
    assert_eq!(queried.members[4].state, MemberState::Idle);
    assert_eq!(queried.tasks.len(), 1);
    assert_eq!(queried.tasks[0].id, "build-wasm");
    assert_eq!(queried.tasks[0].status, TaskStatus::Done);
    assert_eq!(queried.tasks[0].owner.as_deref(), Some("agent-0"));
    assert_eq!(
        queried.tasks[0].summary.as_deref(),
        Some("compiled and verified")
    );
}

#[test]
fn list_boards_returns_all_active_boards() {
    let mut host = MemHost::new();
    assert!(list_boards(&mut host).unwrap().boards.is_empty());

    init_board(&mut host, "beta", "Beta", "Goal B", vec![], false).unwrap();
    init_board(
        &mut host,
        "alpha",
        "Alpha",
        "Goal A",
        vec![MemberSpec {
            name: "lead".into(),
            role: None,
        }],
        false,
    )
    .unwrap();
    post_message(&mut host, "alpha", "lead", "hello", vec![]).unwrap();

    let listed = list_boards(&mut host).unwrap();
    assert_eq!(listed.boards.len(), 2);
    assert_eq!(listed.boards[0].board, "alpha");
    assert_eq!(listed.boards[0].head_seq, 1);
    assert_eq!(listed.boards[0].member_count, 1);
    assert_eq!(listed.boards[1].board, "beta");
    assert_eq!(listed.boards[1].head_seq, 0);
}

#[test]
fn board_count_limit_is_enforced() {
    let mut host = MemHost::new();
    for i in 0..MAX_BOARDS {
        init_board(&mut host, &format!("board-{i}"), "T", "G", vec![], false).unwrap();
    }
    assert!(matches!(
        init_board(&mut host, "board-overflow", "T", "G", vec![], false),
        Err(SwarmError::LimitExceeded {
            what: "boards",
            max: MAX_BOARDS
        })
    ));
}

#[test]
fn overview_panel_renders_switches_boards_and_always_validates() {
    let mut host = MemHost::new();

    // Empty state panel.
    let empty_view = render_overview(&mut host, None).unwrap();
    empty_view.validate().unwrap();
    assert!(has_node(&empty_view.nodes, &|n| matches!(
        n,
        Node::Button { id, .. } if id == REFRESH_BUTTON
    )));

    // Populate two boards with varied member states, tasks and messages.
    init_board(
        &mut host,
        "alpha",
        "Alpha Board",
        "Deliver parser",
        vec![MemberSpec {
            name: "parser".into(),
            role: Some("ast".into()),
        }],
        false,
    )
    .unwrap();
    status(
        &mut host,
        "alpha",
        StatusUpdate {
            member: Some("parser"),
            state: Some("working"),
            summary: Some("implementing lexer"),
            ..Default::default()
        },
    )
    .unwrap();
    status(
        &mut host,
        "alpha",
        StatusUpdate {
            member: Some("verifier"),
            state: Some("blocked"),
            task_id: Some("t-1"),
            task_status: Some("blocked"),
            summary: Some("waiting on parser"),
            ..Default::default()
        },
    )
    .unwrap();
    post_message(
        &mut host,
        "alpha",
        "parser",
        "@verifier almost ready",
        vec![],
    )
    .unwrap();

    init_board(&mut host, "zeta", "Zeta Board", "Ship UI", vec![], false).unwrap();
    status(
        &mut host,
        "zeta",
        StatusUpdate {
            member: Some("designer"),
            state: Some("done"),
            summary: Some("panel ready"),
            ..Default::default()
        },
    )
    .unwrap();
    post_message(&mut host, "zeta", "designer", "UI complete @all", vec![]).unwrap();

    // Default view selects first board (`alpha`) and exposes switch button for `zeta`.
    let view1 = render_overview(&mut host, None).unwrap();
    view1.validate().unwrap();
    assert!(has_node(&view1.nodes, &|n| matches!(
        n,
        Node::Badge { text, tone: Tone::Accent } if text.contains("parser (ast): working")
    )));
    assert!(has_node(&view1.nodes, &|n| matches!(
        n,
        Node::Badge { text, tone: Tone::Danger } if text.contains("verifier: blocked")
    )));
    assert!(has_node(&view1.nodes, &|n| matches!(
        n,
        Node::Button { id, .. } if id == &select_button_id("zeta")
    )));

    // Clicking switch button selects `zeta` and persists preference.
    let view2 = render_overview(
        &mut host,
        Some(&UiEvent {
            element: select_button_id("zeta"),
        }),
    )
    .unwrap();
    view2.validate().unwrap();
    assert!(has_node(&view2.nodes, &|n| matches!(
        n,
        Node::Section { title: Some(title), .. } if title == "Zeta Board (zeta)"
    )));
    assert!(has_node(&view2.nodes, &|n| matches!(
        n,
        Node::Badge { text, tone: Tone::Success } if text.contains("designer: done")
    )));

    // Refresh keeps `zeta` selected without extra writes.
    let puts_before = host.puts;
    let view3 = render_overview(
        &mut host,
        Some(&UiEvent {
            element: REFRESH_BUTTON.into(),
        }),
    )
    .unwrap();
    view3.validate().unwrap();
    assert_eq!(host.puts, puts_before);
    assert!(has_node(&view3.nodes, &|n| matches!(
        n,
        Node::Section { title: Some(title), .. } if title == "Zeta Board (zeta)"
    )));
}

#[test]
fn corrupt_state_and_unsupported_schema_report_typed_errors() {
    let mut host = MemHost::new();
    host.store.insert(INDEX_KEY.into(), vec![0xc1]);
    assert!(matches!(
        list_boards(&mut host),
        Err(SwarmError::CorruptState { .. })
    ));

    let future_index = crate::model::SwarmIndex {
        version: SCHEMA_VERSION + 99,
        boards: vec![],
    };
    host.store.insert(
        INDEX_KEY.into(),
        rmp_serde::to_vec_named(&future_index).unwrap(),
    );
    assert!(matches!(
        list_boards(&mut host),
        Err(SwarmError::UnsupportedSchema { .. })
    ));
}

#[test]
fn overview_panel_validates_at_maximum_scale() {
    let mut host = MemHost::new();
    host.max_bytes = None;
    for i in 0..MAX_BOARDS {
        init_board(
            &mut host,
            &format!("b-{i:02}"),
            &format!("Board {i}"),
            "Scale test",
            vec![],
            false,
        )
        .unwrap();
    }
    for i in 0..crate::model::MAX_MEMBERS_PER_BOARD {
        status(
            &mut host,
            "b-00",
            StatusUpdate {
                member: Some(&format!("m-{i:02}")),
                state: Some("working"),
                summary: Some("busy"),
                ..Default::default()
            },
        )
        .unwrap();
    }
    for i in 0..crate::model::MAX_TASKS_PER_BOARD {
        status(
            &mut host,
            "b-00",
            StatusUpdate {
                task_id: Some(&format!("t-{i:03}")),
                task_status: Some(match i % 4 {
                    0 => "pending",
                    1 => "in_progress",
                    2 => "done",
                    _ => "blocked",
                }),
                summary: Some("work item"),
                ..Default::default()
            },
        )
        .unwrap();
    }
    for i in 0..(MAX_MESSAGES_PER_BOARD + 5) {
        post_message(&mut host, "b-00", "m-00", &format!("msg {i}"), vec![]).unwrap();
    }

    let view = render_overview(&mut host, None).unwrap();
    view.validate().unwrap();
    assert!(has_node(&view.nodes, &|n| matches!(
        n,
        Node::Badge { text, tone: Tone::Warning } if text.contains("older messages evicted")
    )));
}

#[test]
fn host_budget_failure_propagates_with_budget_code() {
    let mut host = MemHost::new();
    host.max_bytes = Some(16);
    let err = init_board(&mut host, "tiny", "Tiny", "Fail quota", vec![], false).unwrap_err();
    let guest: a206_extension_sdk::GuestError = err.into();
    assert_eq!(guest.code, "budget");
}

#[test]
fn reset_keeps_sequence_monotonic_and_reports_cleared_history_gaps() {
    let mut host = MemHost::new();
    init_board(&mut host, "alpha", "Alpha", "Round 1", vec![], false).unwrap();
    for i in 1..=12 {
        post_message(&mut host, "alpha", "coord", &format!("round1 #{i}"), vec![]).unwrap();
    }

    let reset = init_board(&mut host, "alpha", "Alpha", "Round 2", vec![], true).unwrap();
    assert!(reset.reset);
    assert_eq!(reset.head_seq, 12);

    // While the reset board is still empty, stale cursors and old exact seqs
    // report a gap, while a reader caught up through 12 sees no gap.
    let empty_stale = read_messages(
        &mut host,
        "alpha",
        ReadQuery {
            since: Some(5),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(empty_stale.head_seq, 12);
    assert_eq!(empty_stale.oldest_seq, 0);
    assert_eq!(empty_stale.dropped_count, 12);
    assert!(empty_stale.gap);
    assert!(empty_stale.messages.is_empty());

    let empty_zero = read_messages(
        &mut host,
        "alpha",
        ReadQuery {
            since: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(empty_zero.gap);

    let empty_caught_up = read_messages(
        &mut host,
        "alpha",
        ReadQuery {
            since: Some(12),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!empty_caught_up.gap);
    assert!(empty_caught_up.messages.is_empty());

    let empty_old_seq = read_messages(
        &mut host,
        "alpha",
        ReadQuery {
            seqs: Some(vec![1, 12]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(empty_old_seq.gap);
    assert!(empty_old_seq.messages.is_empty());

    let empty_panel = render_overview(&mut host, None).unwrap();
    empty_panel.validate().unwrap();
    assert!(has_node(&empty_panel.nodes, &|n| matches!(
        n,
        Node::Badge { text, tone: Tone::Warning } if text.contains("12 earlier messages cleared")
    )));

    // Post-reset messages continue monotonically from 13, so old cursors see
    // the new post and old exact seq lookups never return post-reset messages.
    let kickoff = post_message(&mut host, "alpha", "coord", "round2 kickoff", vec![]).unwrap();
    assert_eq!(kickoff.seq, 13);
    assert_eq!(kickoff.oldest_seq, 13);
    assert_eq!(kickoff.dropped_count, 12);

    let from_12 = read_messages(
        &mut host,
        "alpha",
        ReadQuery {
            since: Some(12),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!from_12.gap);
    assert_eq!(from_12.messages.len(), 1);
    assert_eq!(from_12.messages[0].seq, 13);
    assert_eq!(from_12.messages[0].text, "round2 kickoff");

    let from_5 = read_messages(
        &mut host,
        "alpha",
        ReadQuery {
            since: Some(5),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(from_5.gap);
    assert_eq!(from_5.messages.len(), 1);
    assert_eq!(from_5.messages[0].seq, 13);

    let lookup_1 = read_messages(
        &mut host,
        "alpha",
        ReadQuery {
            seqs: Some(vec![1]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(lookup_1.gap);
    assert!(lookup_1.messages.is_empty());

    let lookup_13 = read_messages(
        &mut host,
        "alpha",
        ReadQuery {
            seqs: Some(vec![13]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!lookup_13.gap);
    assert_eq!(lookup_13.messages.len(), 1);
    assert_eq!(lookup_13.messages[0].seq, 13);
}

#[test]
fn large_reads_paginate_within_output_budget_with_valid_json_and_continuations() {
    let mut host = MemHost::new();
    init_board(&mut host, "logs", "Logs", "Large outputs", vec![], false).unwrap();

    // Post eight full-sized 8 KiB messages (> 64 KiB raw bodies alone).
    let mut expected_bodies = Vec::new();
    for i in 1..=8u64 {
        let prefix = format!("log-{i:02}:");
        let body = format!("{prefix}{}", "x".repeat(MAX_MESSAGE_BYTES - prefix.len()));
        assert_eq!(body.len(), MAX_MESSAGE_BYTES);
        post_message(&mut host, "logs", "worker", &body, vec![]).unwrap();
        expected_bodies.push(body);
    }

    // Default read (no since/seqs) stays valid JSON under the output budget.
    let default_raw =
        tools::swarm_read(&mut host, &args(&[("board", Value::Str("logs".into()))])).unwrap();
    assert!(
        default_raw.len() <= MAX_READ_OUTPUT_BYTES,
        "got {} bytes",
        default_raw.len()
    );
    let default_json: serde_json::Value = serde_json::from_str(&default_raw).unwrap();
    assert_eq!(default_json["truncated"], true);
    let default_msgs = default_json["messages"].as_array().unwrap();
    assert!(!default_msgs.is_empty() && default_msgs.len() < 8);
    assert_eq!(default_msgs.last().unwrap()["seq"], 8);

    // Forward pagination via `since` + `next_since` recovers all 8 messages intact.
    let mut cursor = 0i64;
    let mut collected = Vec::new();
    let mut pages = 0usize;
    loop {
        pages += 1;
        let raw = tools::swarm_read(
            &mut host,
            &args(&[
                ("board", Value::Str("logs".into())),
                ("since", Value::Int(cursor)),
            ]),
        )
        .unwrap();
        assert!(raw.len() <= MAX_READ_OUTPUT_BYTES);
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        for msg in parsed["messages"].as_array().unwrap() {
            collected.push((
                msg["seq"].as_u64().unwrap(),
                msg["text"].as_str().unwrap().to_string(),
            ));
        }
        if parsed["truncated"].as_bool().unwrap() {
            cursor = parsed["next_since"].as_i64().unwrap();
        } else {
            assert!(parsed.get("next_since").is_none());
            break;
        }
    }
    assert!(pages >= 2);
    assert_eq!(collected.len(), 8);
    for (idx, (seq, text)) in collected.iter().enumerate() {
        assert_eq!(*seq, (idx + 1) as u64);
        assert_eq!(text, &expected_bodies[idx]);
    }

    // Exact `seqs` pagination returns `remaining_seqs` for complete follow-up.
    let mut remaining: Vec<Value> = (1..=8).map(Value::Int).collect();
    let mut seq_collected = Vec::new();
    let mut seq_pages = 0usize;
    while !remaining.is_empty() {
        seq_pages += 1;
        let raw = tools::swarm_read(
            &mut host,
            &args(&[
                ("board", Value::Str("logs".into())),
                ("seqs", Value::List(remaining)),
            ]),
        )
        .unwrap();
        assert!(raw.len() <= MAX_READ_OUTPUT_BYTES);
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        for msg in parsed["messages"].as_array().unwrap() {
            seq_collected.push(msg["seq"].as_u64().unwrap());
        }
        if parsed["truncated"].as_bool().unwrap() {
            remaining = parsed["remaining_seqs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| Value::Int(v.as_i64().unwrap()))
                .collect();
            assert!(!remaining.is_empty());
        } else {
            assert!(parsed.get("remaining_seqs").is_none());
            remaining = Vec::new();
        }
    }
    assert!(seq_pages >= 2);
    assert_eq!(seq_collected, vec![1, 2, 3, 4, 5, 6, 7, 8]);

    // Worst-case JSON escaping (control characters expand 6x) still fits.
    init_board(&mut host, "esc", "Esc", "Escaping", vec![], false).unwrap();
    let escaped_text = "\u{0001}".repeat(MAX_MESSAGE_BYTES);
    post_message(&mut host, "esc", "worker", &escaped_text, vec![]).unwrap();
    let esc_raw =
        tools::swarm_read(&mut host, &args(&[("board", Value::Str("esc".into()))])).unwrap();
    assert!(esc_raw.len() <= MAX_READ_OUTPUT_BYTES);
    let esc_json: serde_json::Value = serde_json::from_str(&esc_raw).unwrap();
    assert_eq!(esc_json["messages"][0]["text"], escaped_text);
}

#[test]
fn failed_board_creation_at_quota_boundary_leaves_no_unlisted_board() {
    let mut host = MemHost::new();
    init_board(&mut host, "seed", "Seed", "Fill space", vec![], false).unwrap();

    // Measure the exact encoded sizes of a candidate new board and updated index.
    let probe_board = Board::new("extra".into(), "Extra".into(), "Boundary".into());
    let board_entry_bytes =
        board_key("extra").len() + rmp_serde::to_vec_named(&probe_board).unwrap().len();
    let mut probe_index = crate::board::load_index(&mut host).unwrap();
    let old_index_bytes = INDEX_KEY.len() + rmp_serde::to_vec_named(&probe_index).unwrap().len();
    probe_index.boards.push("extra".into());
    probe_index.boards.sort();
    let new_index_bytes = INDEX_KEY.len() + rmp_serde::to_vec_named(&probe_index).unwrap().len();
    let index_growth = new_index_bytes - old_index_bytes;
    assert!(index_growth > 0);

    // Set quota so the new board alone would fit, or the index growth alone
    // would fit, but both together exceed the quota by 1 byte.
    let before_store = host.store.clone();
    let before_bytes = host.total_bytes();
    host.max_bytes = Some(before_bytes + board_entry_bytes + index_growth - 1);

    let err = init_board(&mut host, "extra", "Extra", "Boundary", vec![], false).unwrap_err();
    assert!(matches!(
        err,
        SwarmError::Host(HostFailure {
            code: HostErrorCode::Budget,
            ..
        })
    ));

    // Direct read, board list, and raw KV store must all remain clean.
    assert!(matches!(
        read_messages(&mut host, "extra", ReadQuery::default()),
        Err(SwarmError::BoardNotFound(ref id)) if id == "extra"
    ));
    let listed = list_boards(&mut host).unwrap();
    assert_eq!(listed.boards.len(), 1);
    assert_eq!(listed.boards[0].board, "seed");
    assert_eq!(host.store, before_store);

    // Also verify fresh-store rollback when no index key existed yet.
    let mut fresh = MemHost::new();
    let fresh_index_bytes = INDEX_KEY.len()
        + rmp_serde::to_vec_named(&crate::model::SwarmIndex {
            version: SCHEMA_VERSION,
            boards: vec!["extra".into()],
        })
        .unwrap()
        .len();
    fresh.max_bytes = Some(fresh_index_bytes + board_entry_bytes - 1);
    let err = init_board(&mut fresh, "extra", "Extra", "Boundary", vec![], false).unwrap_err();
    assert!(matches!(
        err,
        SwarmError::Host(HostFailure {
            code: HostErrorCode::Budget,
            ..
        })
    ));
    assert!(fresh.store.is_empty());
}

#[test]
fn unicode_emails_do_not_create_false_mentions() {
    assert!(extract_mentions("Contact josé@example.com for details").is_empty());
    assert!(extract_mentions("用户@example.com αβγ@worker-1 ١٢٣@bob @workeré").is_empty());
    assert_eq!(
        extract_mentions("Contact josé@example.com, （@worker-1）, 你好，@alice! — @bob. and @all"),
        vec![
            "worker-1".to_string(),
            "alice".to_string(),
            "bob".to_string(),
            "all".to_string(),
        ]
    );

    let mut host = MemHost::new();
    init_board(&mut host, "mail", "Mail", "Mentions", vec![], false).unwrap();
    let posted = post_message(
        &mut host,
        "mail",
        "coord",
        "Contact josé@example.com for details",
        vec![],
    )
    .unwrap();
    assert!(posted.mentions.is_empty());

    let filtered = read_messages(
        &mut host,
        "mail",
        ReadQuery {
            mention: Some("example"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(filtered.messages.is_empty());
}

#[test]
fn status_validates_all_fields_and_limits_before_mutating_and_returns_compact_ack() {
    let mut host = MemHost::new();
    init_board(
        &mut host,
        "atomic",
        "Atomic",
        "Validate first",
        vec![],
        false,
    )
    .unwrap();

    // Invalid task_status alongside a valid new member must not persist the member.
    let puts_before = host.puts;
    assert!(matches!(
        status(
            &mut host,
            "atomic",
            StatusUpdate {
                member: Some("new-member"),
                state: Some("working"),
                task_id: Some("task-1"),
                task_status: Some("invalid_status"),
                ..Default::default()
            },
        ),
        Err(SwarmError::Invalid {
            field: "task_status",
            ..
        })
    ));
    assert_eq!(host.puts, puts_before);

    // Combining query pagination flags with update fields is refused before touching state.
    assert!(matches!(
        status(
            &mut host,
            "atomic",
            StatusUpdate {
                member: Some("new-member"),
                cursor: Some("member:a"),
                ..Default::default()
            },
        ),
        Err(SwarmError::Invalid {
            field: "cursor",
            ..
        })
    ));
    assert!(matches!(
        status(
            &mut host,
            "atomic",
            StatusUpdate {
                member: Some("new-member"),
                limit: Some(10),
                ..Default::default()
            },
        ),
        Err(SwarmError::Invalid { field: "limit", .. })
    ));
    assert_eq!(host.puts, puts_before);

    // Invalid cursor / zero limit rejected cleanly.
    for bad_cursor in [
        "",
        "member:",
        "task:",
        "other:foo",
        "member:all",
        "task:Bad",
    ] {
        assert!(
            matches!(
                status(
                    &mut host,
                    "atomic",
                    StatusUpdate {
                        cursor: Some(bad_cursor),
                        ..Default::default()
                    },
                ),
                Err(SwarmError::Invalid {
                    field: "cursor",
                    ..
                })
            ),
            "expected invalid cursor: {bad_cursor}"
        );
    }
    assert!(matches!(
        status(
            &mut host,
            "atomic",
            StatusUpdate {
                limit: Some(0),
                ..Default::default()
            },
        ),
        Err(SwarmError::Invalid { field: "limit", .. })
    ));

    // Fill tasks to capacity, then try adding a new member + overflowing task together:
    // capacity check must reject without adding the new member.
    for i in 0..MAX_TASKS_PER_BOARD {
        status(
            &mut host,
            "atomic",
            StatusUpdate {
                task_id: Some(&format!("t-{i:03}")),
                task_status: Some("pending"),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let puts_at_cap = host.puts;
    assert!(matches!(
        status(
            &mut host,
            "atomic",
            StatusUpdate {
                member: Some("should-not-commit"),
                state: Some("working"),
                task_id: Some("t-overflow"),
                task_status: Some("in_progress"),
                ..Default::default()
            },
        ),
        Err(SwarmError::LimitExceeded {
            what: "tasks per board",
            max: MAX_TASKS_PER_BOARD,
        })
    ));
    assert_eq!(host.puts, puts_at_cap);
    let snap = unwrap_snapshot(status(&mut host, "atomic", StatusUpdate::default()).unwrap());
    assert_eq!(snap.member_count, 0);
    assert_eq!(snap.task_count, MAX_TASKS_PER_BOARD);

    // Worst-case escaped mutation acknowledgement stays far below the output budget.
    let esc_role = "\u{0001}".repeat(MAX_ROLE_BYTES);
    let esc_summary = "\u{0001}".repeat(MAX_SUMMARY_BYTES);
    init_board(
        &mut host,
        "esc-ack",
        &"\u{0001}".repeat(crate::model::MAX_TITLE_BYTES),
        &"\u{0001}".repeat(crate::model::MAX_GOAL_BYTES),
        vec![MemberSpec {
            name: "m-0000000000000000000001".into(),
            role: Some(esc_role),
        }],
        false,
    )
    .unwrap();
    let ack_raw = tools::swarm_status(
        &mut host,
        &args(&[
            ("board", Value::Str("esc-ack".into())),
            ("member", Value::Str("m-0000000000000000000001".into())),
            ("state", Value::Str("working".into())),
            ("task_id", Value::Str("t-0000000000000000000001".into())),
            ("task_status", Value::Str("in_progress".into())),
            ("summary", Value::Str(esc_summary)),
        ]),
    )
    .unwrap();
    assert!(
        ack_raw.len() <= MAX_STATUS_OUTPUT_BYTES,
        "worst-case mutation ack was {} bytes",
        ack_raw.len()
    );
    let ack_json: serde_json::Value = serde_json::from_str(&ack_raw).unwrap();
    assert_eq!(ack_json["updated"], true);
    assert!(ack_json.get("members").is_none());
    assert!(ack_json.get("tasks").is_none());
}

#[test]
fn large_status_updates_and_queries_paginate_within_output_budget() {
    let mut host = MemHost::new();
    init_board(
        &mut host,
        "scale",
        "Scale Board",
        "128 full-size tasks",
        vec![],
        false,
    )
    .unwrap();

    // Register 8 members with 512-byte summaries and 128 tasks with 512-byte summaries
    // (> 68 KiB raw summaries alone, well over the 64 KiB gateway output cap).
    let mut expected_members = Vec::new();
    for i in 0..8usize {
        let name = format!("m-{i:02}");
        let prefix = format!("member-{i:02}:");
        let summary = format!("{prefix}{}", "m".repeat(MAX_SUMMARY_BYTES - prefix.len()));
        let raw = tools::swarm_status(
            &mut host,
            &args(&[
                ("board", Value::Str("scale".into())),
                ("member", Value::Str(name.clone())),
                ("state", Value::Str("working".into())),
                ("summary", Value::Str(summary.clone())),
            ]),
        )
        .unwrap();
        assert!(raw.len() <= MAX_STATUS_OUTPUT_BYTES);
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["updated"], true);
        assert_eq!(parsed["member"]["name"], name);
        assert_eq!(parsed["member_count"], i + 1);
        assert!(parsed.get("members").is_none());
        assert!(parsed.get("tasks").is_none());
        expected_members.push((name, summary));
    }

    let mut expected_tasks = Vec::new();
    for i in 0..MAX_TASKS_PER_BOARD {
        let id = format!("t-{i:03}");
        let prefix = format!("task-{i:03}:");
        let summary = format!("{prefix}{}", "t".repeat(MAX_SUMMARY_BYTES - prefix.len()));
        let raw = tools::swarm_status(
            &mut host,
            &args(&[
                ("board", Value::Str("scale".into())),
                ("task_id", Value::Str(id.clone())),
                ("task_status", Value::Str("in_progress".into())),
                ("summary", Value::Str(summary.clone())),
            ]),
        )
        .unwrap();
        // Every update response stays compact even once the board exceeds 64 KiB.
        assert!(
            raw.len() < 4096,
            "mutation ack should stay compact, got {} bytes",
            raw.len()
        );
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["updated"], true);
        assert_eq!(parsed["task"]["id"], id);
        assert_eq!(parsed["task_count"], i + 1);
        expected_tasks.push((id, summary));
    }

    // Paginated read-only query recovers all members and all 128 tasks with zero duplicates.
    let puts_before = host.puts;
    let mut cursor: Option<String> = None;
    let mut seen_members = Vec::new();
    let mut seen_tasks = Vec::new();
    let mut pages = 0usize;
    loop {
        pages += 1;
        let mut call_args = vec![("board", Value::Str("scale".into()))];
        if let Some(ref c) = cursor {
            call_args.push(("cursor", Value::Str(c.clone())));
        }
        let raw = tools::swarm_status(&mut host, &args(&call_args)).unwrap();
        assert!(
            raw.len() <= MAX_STATUS_OUTPUT_BYTES,
            "page {pages} exceeded budget: {} bytes",
            raw.len()
        );
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["member_count"], 8);
        assert_eq!(parsed["task_count"], MAX_TASKS_PER_BOARD);
        for m in parsed["members"].as_array().unwrap() {
            seen_members.push((
                m["name"].as_str().unwrap().to_string(),
                m["summary"].as_str().unwrap().to_string(),
            ));
        }
        for t in parsed["tasks"].as_array().unwrap() {
            seen_tasks.push((
                t["id"].as_str().unwrap().to_string(),
                t["summary"].as_str().unwrap().to_string(),
            ));
        }
        if parsed["truncated"].as_bool().unwrap() {
            let next = parsed["next_cursor"].as_str().unwrap().to_string();
            assert_ne!(cursor.as_deref(), Some(next.as_str()));
            cursor = Some(next);
        } else {
            assert!(parsed.get("next_cursor").is_none());
            break;
        }
    }
    assert_eq!(
        host.puts, puts_before,
        "status queries must not write state"
    );
    assert!(pages >= 2, "expected multiple pages for >64 KiB status");
    assert_eq!(seen_members, expected_members);
    assert_eq!(seen_tasks, expected_tasks);

    // Explicit `limit` landing exactly on the last member transitions cleanly to tasks.
    let page_members = unwrap_snapshot(
        status(
            &mut host,
            "scale",
            StatusUpdate {
                limit: Some(8),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    assert_eq!(page_members.members.len(), 8);
    assert!(page_members.tasks.is_empty());
    assert!(page_members.truncated);
    assert_eq!(page_members.next_cursor.as_deref(), Some("member:m-07"));

    let page_tasks = unwrap_snapshot(
        status(
            &mut host,
            "scale",
            StatusUpdate {
                cursor: page_members.next_cursor.as_deref(),
                limit: Some(5),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    assert!(page_tasks.members.is_empty());
    assert_eq!(
        page_tasks
            .tasks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        vec!["t-000", "t-001", "t-002", "t-003", "t-004"]
    );
    assert!(page_tasks.truncated);
    assert_eq!(page_tasks.next_cursor.as_deref(), Some("task:t-004"));

    // Cursor past the last task yields an empty non-truncated page.
    let past_end = unwrap_snapshot(
        status(
            &mut host,
            "scale",
            StatusUpdate {
                cursor: Some("task:zzzz"),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    assert!(past_end.members.is_empty());
    assert!(past_end.tasks.is_empty());
    assert!(!past_end.truncated);
    assert!(past_end.next_cursor.is_none());

    // Worst-case JSON escaping across many members also paginates cleanly across
    // multiple member pages before moving into tasks.
    let mut esc_host = MemHost::new();
    esc_host.max_bytes = None;
    init_board(&mut esc_host, "esc", "Esc", "Escaped roster", vec![], false).unwrap();
    let esc_summary = "\u{0001}".repeat(MAX_SUMMARY_BYTES);
    for i in 0..MAX_MEMBERS_PER_BOARD {
        status(
            &mut esc_host,
            "esc",
            StatusUpdate {
                member: Some(&format!("m-{i:02}")),
                state: Some("working"),
                summary: Some(&esc_summary),
                ..Default::default()
            },
        )
        .unwrap();
    }
    for i in 0..4usize {
        status(
            &mut esc_host,
            "esc",
            StatusUpdate {
                task_id: Some(&format!("t-{i:02}")),
                task_status: Some("pending"),
                summary: Some(&esc_summary),
                ..Default::default()
            },
        )
        .unwrap();
    }

    let mut esc_cursor: Option<String> = None;
    let mut esc_member_ids = Vec::new();
    let mut esc_task_ids = Vec::new();
    let mut esc_pages = 0usize;
    loop {
        esc_pages += 1;
        let mut call_args = vec![("board", Value::Str("esc".into()))];
        if let Some(ref c) = esc_cursor {
            call_args.push(("cursor", Value::Str(c.clone())));
        }
        let raw = tools::swarm_status(&mut esc_host, &args(&call_args)).unwrap();
        assert!(raw.len() <= MAX_STATUS_OUTPUT_BYTES);
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        for m in parsed["members"].as_array().unwrap() {
            esc_member_ids.push(m["name"].as_str().unwrap().to_string());
        }
        for t in parsed["tasks"].as_array().unwrap() {
            esc_task_ids.push(t["id"].as_str().unwrap().to_string());
        }
        if parsed["truncated"].as_bool().unwrap() {
            esc_cursor = Some(parsed["next_cursor"].as_str().unwrap().to_string());
        } else {
            break;
        }
    }
    assert!(esc_pages >= 4);
    assert_eq!(esc_member_ids.len(), MAX_MEMBERS_PER_BOARD);
    assert_eq!(esc_task_ids, vec!["t-00", "t-01", "t-02", "t-03"]);
}
