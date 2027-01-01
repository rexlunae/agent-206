//! Tickets through the gateway's typed commands (docs/spec/tickets.md).
use a206_core::{
    AgentDraft, Command, ErrorKind, Function, Id, Reply, Staffing, ToolBudget,
    tickets::{
        Actor, AgentBlock, Arrival, Link, Party, Requester, StatusChange, TicketChange,
        TicketDraft, TicketEdit, TicketEvent, TicketKind, TicketPriority, TicketQuery,
        TicketStatus, TicketView, WaitingOn,
    },
};
use a206_protocol::Request;
use a206_runtime::gateway::Gateway;
use std::collections::BTreeSet;

fn nonce() -> String {
    Id::new_v4().simple().to_string()
}

async fn send(gateway: &Gateway, body: Command) -> Reply {
    gateway
        .request(Request {
            id: Id::new_v4(),
            body,
        })
        .await
        .body
}

fn kind(reply: Reply) -> Option<ErrorKind> {
    match reply {
        Reply::Error(report) => Some(report.kind),
        _ => None,
    }
}

fn view(reply: Reply) -> TicketView {
    match reply {
        Reply::Ticket(view) => *view,
        other => panic!("expected a ticket, got {other:?}"),
    }
}

struct Board {
    gateway: Gateway,
    project: Id,
    agent: String,
}

/// A project with one staffed agent.
async fn board(profile: &std::path::Path, workspace: &std::path::Path) -> Board {
    let gateway = Gateway::open(profile).unwrap();
    let Reply::Project(project) = send(
        &gateway,
        Command::CreateProject {
            name: "Books 2".into(),
            root: workspace.to_path_buf(),
            create: false,
        },
    )
    .await
    else {
        panic!("project creation failed");
    };
    let agent = "writer".to_owned();
    hire(&gateway, project.id, &agent).await;
    Board {
        gateway,
        project: project.id,
        agent,
    }
}

fn agent_draft(id: &str) -> AgentDraft {
    AgentDraft {
        id: id.into(),
        name: nonce(),
        role: nonce(),
        personality: None,
        function: Function::Code,
        instructions: String::new(),
        model: None,
        helper_models: vec![],
        capabilities: None,
        everywhere: Default::default(),
        tool_permissions: Default::default(),
        routes: vec![],
        reviewers: vec![],
        skills: vec![],
        max_active: 2,
        effort: None,
        accepts_from: vec![],
        avatar: None,
        disabled: false,
    }
}

/// Save agent `agent` and staff it on `project`.
async fn hire(gateway: &Gateway, project: Id, agent: &str) {
    let saved = send(
        gateway,
        Command::SaveAgent {
            draft: agent_draft(agent),
            expected_digest: None,
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    let staffed = send(
        gateway,
        Command::SetStaffing {
            staffing: staffing(agent, project),
            expected: None,
        },
    )
    .await;
    assert_eq!(staffed, Reply::Ok);
}

fn staffing(agent: &str, project: Id) -> Staffing {
    Staffing {
        agent: agent.into(),
        project,
        capabilities: BTreeSet::new(),
        tool_permissions: Default::default(),
        budget: ToolBudget::default(),
        daily_tokens: None,
        default: false,
    }
}

impl Board {
    fn draft(&self, title: &str) -> TicketDraft {
        TicketDraft {
            project: self.project,
            kind: TicketKind::Task,
            title: title.into(),
            brief: nonce(),
            acceptance: vec![],
            priority: TicketPriority::Normal,
            owner: Party::Agent(self.agent.clone()),
            parent: None,
            depends_on: BTreeSet::new(),
            links: vec![],
            backlog: false,
        }
    }
    async fn open(&self, draft: TicketDraft) -> Reply {
        send(&self.gateway, Command::OpenTicket { draft }).await
    }
    async fn change(&self, id: Id, revision: Option<u64>, change: TicketChange) -> Reply {
        send(
            &self.gateway,
            Command::ChangeTicket {
                id,
                expected_revision: revision,
                change,
            },
        )
        .await
    }
    async fn get(&self, id: Id) -> TicketView {
        view(send(&self.gateway, Command::Ticket { id }).await)
    }
    async fn status(&self, id: Id, status: StatusChange) -> Reply {
        let revision = self.get(id).await.ticket.revision;
        self.change(id, Some(revision), TicketChange::Status(status))
            .await
    }
    fn edit(view: &TicketView) -> TicketEdit {
        let t = &view.ticket;
        TicketEdit {
            title: t.title.clone(),
            brief: t.brief.clone(),
            priority: t.priority,
            parent: t.parent,
            depends_on: t.depends_on.clone(),
            links: t.links.clone(),
        }
    }
}

#[tokio::test]
async fn tickets_are_opened_with_keys_bounds_and_owners_staffed_on_the_project() {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = board(profile.path(), workspace.path()).await;

    // Unstaffed owners, unknown projects and fields past their limits are
    // refused, naming the field.
    let mut stranger = board.draft("t");
    stranger.owner = Party::Agent("stranger".into());
    assert_eq!(kind(board.open(stranger).await), Some(ErrorKind::Conflict));
    let mut lost = board.draft("t");
    lost.project = Id::new_v4();
    assert_eq!(kind(board.open(lost).await), Some(ErrorKind::NotFound));
    let Reply::Error(long) = board.open(board.draft(&"x".repeat(161))).await else {
        panic!("a long title was accepted");
    };
    assert_eq!(long.kind, ErrorKind::InvalidRequest);
    assert!(long.message.starts_with("title"), "{}", long.message);
    let mut links = board.draft("t");
    links.links = vec![Link::Url(String::new())];
    assert_eq!(
        kind(board.open(links).await),
        Some(ErrorKind::InvalidRequest)
    );

    let mut first = board.draft("Write chapter one");
    first.acceptance = vec!["The chapter builds".into()];
    let first = view(board.open(first).await);
    let t = &first.ticket;
    assert_eq!(t.key, "BOOKS2-1");
    assert_eq!(t.status, TicketStatus::Ready);
    assert_eq!(t.assignee, Party::Agent(board.agent.clone()));
    assert_eq!(t.acceptance[0].id, 1);
    assert_eq!(t.next_criterion, 2);
    assert!(matches!(
        first.recent.last().unwrap().event,
        TicketEvent::Opened
    ));

    // A ticket opened in the backlog stays there; keys count on.
    let mut later = board.draft("Later");
    later.backlog = true;
    let later = view(board.open(later).await).ticket;
    assert_eq!(
        (later.key.as_str(), later.status),
        ("BOOKS2-2", TicketStatus::Backlog)
    );

    // The project's notice tells clients its board changed.
    let Reply::Events(events) = send(&board.gateway, Command::Events { after: 0 }).await else {
        panic!("no events");
    };
    assert!(events.iter().any(|e| matches!(
        e.kind,
        a206_core::EventKind::ProjectChanged { id } if id == board.project
    )));

    // Tickets outlive the gateway process, and numbers are never reused.
    let project = board.project;
    drop(board);
    let gateway = Gateway::open(profile.path()).unwrap();
    let again = Board {
        gateway,
        project,
        agent: "writer".into(),
    };
    assert_eq!(again.get(first.ticket.id).await.ticket, first.ticket);
    let third = view(again.open(again.draft("Third")).await).ticket;
    assert_eq!(third.key, "BOOKS2-3");
}

#[tokio::test]
async fn changes_name_the_revision_they_read_and_keep_an_append_only_history() {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = board(profile.path(), workspace.path()).await;
    let opened = view(board.open(board.draft("Index")).await).ticket;

    // A stale revision is a conflict; a missing one is refused, except for
    // comments, which never conflict.
    let mut edit = Board::edit(&board.get(opened.id).await);
    edit.title = "Index, sorted".into();
    assert_eq!(
        kind(
            board
                .change(opened.id, Some(0), TicketChange::Edit(edit.clone()))
                .await
        ),
        Some(ErrorKind::Conflict)
    );
    assert_eq!(
        kind(
            board
                .change(opened.id, None, TicketChange::Edit(edit.clone()))
                .await
        ),
        Some(ErrorKind::InvalidRequest)
    );
    let edited = view(
        board
            .change(
                opened.id,
                Some(opened.revision),
                TicketChange::Edit(edit.clone()),
            )
            .await,
    );
    assert_eq!(edited.ticket.title, "Index, sorted");
    assert_eq!(edited.ticket.revision, opened.revision + 1);
    // An edit that changes nothing is refused rather than recorded.
    assert_eq!(
        kind(
            board
                .change(
                    opened.id,
                    Some(edited.ticket.revision),
                    TicketChange::Edit(edit)
                )
                .await
        ),
        Some(ErrorKind::Conflict)
    );
    let commented = view(
        board
            .change(opened.id, None, TicketChange::Comment("Looks right".into()))
            .await,
    );
    assert!(matches!(
        &commented.recent[0],
        entry if entry.by == Actor::User && entry.event == TicketEvent::Comment("Looks right".into())
    ));

    // History reads in pages, newest first, with sequence numbers that only
    // grow.
    let Reply::TicketHistory(page) = send(
        &board.gateway,
        Command::TicketHistory {
            id: opened.id,
            before: None,
            limit: 2,
        },
    )
    .await
    else {
        panic!("no history");
    };
    assert_eq!(page.entries.len(), 2);
    assert_eq!(page.next, Some(page.entries[1].seq));
    let Reply::TicketHistory(rest) = send(
        &board.gateway,
        Command::TicketHistory {
            id: opened.id,
            before: page.next,
            limit: 50,
        },
    )
    .await
    else {
        panic!("no history");
    };
    assert_eq!(rest.next, None);
    let seqs: Vec<u64> = page
        .entries
        .iter()
        .chain(&rest.entries)
        .map(|entry| entry.seq)
        .collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).rev().collect::<Vec<_>>());
    assert!(matches!(
        rest.entries.last().unwrap().event,
        TicketEvent::Opened
    ));
}

#[tokio::test]
async fn closing_needs_evidence_and_releases_tickets_that_waited_on_it() {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = board(profile.path(), workspace.path()).await;
    let mut draft = board.draft("Draft");
    draft.acceptance = vec!["It compiles".into(), "Tests pass".into()];
    let first = view(board.open(draft).await).ticket;
    let mut after = board.draft("Review");
    after.depends_on = [first.id].into();
    let after = view(board.open(after).await).ticket;
    // A ticket that depends on an open one waits for it.
    assert_eq!(after.status, TicketStatus::Waiting);
    assert_eq!(after.waiting, Some(WaitingOn::Tickets([first.id].into())));
    // Neither may Ready it while that dependency is open.
    assert_eq!(
        kind(board.status(after.id, StatusChange::Ready).await),
        Some(ErrorKind::Conflict)
    );
    // Nor may a dependency loop form.
    let mut looped = Board::edit(&board.get(first.id).await);
    looped.depends_on = [after.id].into();
    assert_eq!(
        kind(
            board
                .change(first.id, Some(first.revision), TicketChange::Edit(looped))
                .await
        ),
        Some(ErrorKind::InvalidRequest)
    );

    // Done needs every criterion checked with evidence.
    assert_eq!(
        kind(board.status(first.id, StatusChange::Done).await),
        Some(ErrorKind::Conflict)
    );
    let current = board.get(first.id).await.ticket;
    assert_eq!(
        kind(
            board
                .change(
                    first.id,
                    Some(current.revision),
                    TicketChange::Check {
                        criterion: 1,
                        evidence: " ".into(),
                    },
                )
                .await
        ),
        Some(ErrorKind::InvalidRequest)
    );
    let checked = view(
        board
            .change(
                first.id,
                Some(current.revision),
                TicketChange::Check {
                    criterion: 1,
                    evidence: "cargo build: ok".into(),
                },
            )
            .await,
    )
    .ticket;
    let check = checked.acceptance[0].check.as_ref().unwrap();
    assert_eq!(
        (check.evidence.as_str(), &check.by),
        ("cargo build: ok", &Actor::User)
    );
    // The user may drop a criterion; the history keeps it.
    let dropped = view(
        board
            .change(
                first.id,
                Some(checked.revision),
                TicketChange::RemoveCriterion(2),
            )
            .await,
    );
    assert!(dropped.recent.iter().any(|e| e.event
        == TicketEvent::CriterionRemoved {
            id: 2,
            text: "Tests pass".into()
        }));

    // Closing it returns the waiting ticket to Ready, as the gateway.
    let done = view(board.status(first.id, StatusChange::Done).await).ticket;
    assert_eq!(done.status, TicketStatus::Done);
    let released = board.get(after.id).await;
    assert_eq!(released.ticket.status, TicketStatus::Ready);
    assert_eq!(released.ticket.waiting, None);
    assert_eq!(released.recent[0].by, Actor::Gateway);

    // A closed ticket takes no criteria; cancelling needs a reason; a
    // closed ticket reopens.
    assert_eq!(
        kind(
            board
                .change(
                    first.id,
                    Some(done.revision),
                    TicketChange::AddCriterion("x".into())
                )
                .await
        ),
        Some(ErrorKind::Conflict)
    );
    assert_eq!(
        kind(
            board
                .status(after.id, StatusChange::Cancel { reason: "".into() })
                .await
        ),
        Some(ErrorKind::InvalidRequest)
    );
    let cancelled = view(
        board
            .status(
                after.id,
                StatusChange::Cancel {
                    reason: "Not needed".into(),
                },
            )
            .await,
    )
    .ticket;
    assert_eq!(cancelled.status, TicketStatus::Cancelled);
    let reopened = view(board.status(after.id, StatusChange::Reopen).await).ticket;
    assert_eq!(reopened.status, TicketStatus::Ready);
}

#[tokio::test]
async fn the_trail_and_queue_show_who_holds_each_ticket() {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = board(profile.path(), workspace.path()).await;
    let writer = Party::Agent(board.agent.clone());
    let mut urgent = board.draft("Urgent");
    urgent.priority = TicketPriority::Urgent;
    let normal = view(board.open(board.draft("Normal")).await).ticket;
    let urgent = view(board.open(urgent).await).ticket;
    let mut mine = board.draft("Mine");
    mine.owner = Party::User;
    let mine = view(board.open(mine).await).ticket;

    // Waiting on the user hands the ticket to the user until it is ready
    // again.
    let waiting = view(
        board
            .status(normal.id, StatusChange::Wait(WaitingOn::User))
            .await,
    )
    .ticket;
    assert_eq!(waiting.assignee, Party::User);
    assert_eq!(waiting.owner, writer);
    let resumed = view(board.status(normal.id, StatusChange::Ready).await).ticket;
    assert_eq!(resumed.assignee, writer);
    // Reassigning moves owner and assignee together.
    let given = view(
        board
            .change(
                mine.id,
                Some(mine.revision),
                TicketChange::Assign { to: writer.clone() },
            )
            .await,
    )
    .ticket;
    assert_eq!(
        (given.owner.clone(), given.assignee.clone()),
        (writer.clone(), writer.clone())
    );

    let Reply::TicketTrail(trail) =
        send(&board.gateway, Command::TicketTrail { id: normal.id }).await
    else {
        panic!("no trail");
    };
    let steps: Vec<(Party, Arrival)> = trail
        .steps
        .iter()
        .map(|step| (step.holder.clone(), step.how))
        .collect();
    assert_eq!(
        steps,
        [
            (writer.clone(), Arrival::Opened),
            (Party::User, Arrival::AskedUser),
            (writer.clone(), Arrival::Resumed),
        ]
    );
    assert!(trail.steps[0].held_for.is_some());
    assert_eq!(trail.steps[2].held_for, None);

    // The queue lists Ready tickets in the order the agent takes them:
    // priority first.
    let Reply::AgentQueue(queue) = send(
        &board.gateway,
        Command::AgentQueue {
            agent: board.agent.clone(),
        },
    )
    .await
    else {
        panic!("no queue");
    };
    let ready: Vec<Id> = queue.ready.iter().map(|t| t.id).collect();
    assert_eq!(ready[0], urgent.id);
    assert_eq!(ready.len(), 3);
    assert_eq!(queue.max_active, 2);
    assert_eq!(queue.active_count, 0);
    assert_eq!(
        kind(
            send(
                &board.gateway,
                Command::AgentQueue {
                    agent: "nobody".into()
                }
            )
            .await
        ),
        Some(ErrorKind::NotFound)
    );

    // Lists page newest first and filter by status and assignee.
    let query = |limit, before| TicketQuery {
        project: board.project,
        limit,
        before,
        ..Default::default()
    };
    let Reply::Tickets(page) = send(
        &board.gateway,
        Command::Tickets {
            query: query(2, None),
        },
    )
    .await
    else {
        panic!("no tickets");
    };
    assert_eq!(
        page.tickets.iter().map(|t| t.id).collect::<Vec<_>>(),
        [mine.id, urgent.id]
    );
    // Each summary names who asked and the latest handoff (TKT-094/095).
    let summary = &page.tickets[0];
    assert_eq!(summary.requester, Requester::User);
    let last = summary.last_held.as_ref().unwrap();
    assert_eq!(
        (last.from.clone(), last.to.clone(), last.how),
        (Some(Party::User), writer.clone(), Arrival::Assigned)
    );
    let opened = page.tickets[1].last_held.as_ref().unwrap();
    assert_eq!(
        (opened.from.clone(), opened.to.clone(), opened.how),
        (None, writer.clone(), Arrival::Opened)
    );
    let Reply::Tickets(rest) = send(
        &board.gateway,
        Command::Tickets {
            query: query(2, page.next),
        },
    )
    .await
    else {
        panic!("no tickets");
    };
    assert_eq!(
        rest.tickets.iter().map(|t| t.id).collect::<Vec<_>>(),
        [normal.id]
    );
    assert_eq!(rest.next, None);
    let mut by_user = query(50, None);
    by_user.assignee = Some(Party::User);
    let Reply::Tickets(none) = send(&board.gateway, Command::Tickets { query: by_user }).await
    else {
        panic!("no tickets");
    };
    assert!(none.tickets.is_empty());
    let mut text = query(50, None);
    text.text = Some("urg".into());
    let Reply::Tickets(found) = send(&board.gateway, Command::Tickets { query: text }).await else {
        panic!("no tickets");
    };
    assert_eq!(found.tickets.len(), 1);
}

#[tokio::test]
async fn goals_count_their_children_and_parents_nest_at_most_eight_deep() {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = board(profile.path(), workspace.path()).await;
    let mut goal = board.draft("Ship the book");
    goal.kind = TicketKind::Goal;
    goal.owner = Party::User;
    let goal = view(board.open(goal).await).ticket;
    let mut parent = goal.id;
    let mut chain = vec![];
    for depth in 2..=8 {
        let mut child = board.draft(&format!("Level {depth}"));
        child.parent = Some(parent);
        parent = view(board.open(child).await).ticket.id;
        chain.push(parent);
    }
    let mut too_deep = board.draft("Level 9");
    too_deep.parent = Some(parent);
    assert_eq!(
        kind(board.open(too_deep).await),
        Some(ErrorKind::InvalidRequest)
    );
    // Moving a subtree under a deeper parent counts its descendants too.
    let mut lone = board.draft("Lone");
    lone.parent = Some(chain[5]);
    let lone = view(board.open(lone).await).ticket;
    let mut moved = Board::edit(&board.get(chain[0]).await);
    moved.parent = Some(lone.id);
    let revision = board.get(chain[0]).await.ticket.revision;
    assert_eq!(
        kind(
            board
                .change(chain[0], Some(revision), TicketChange::Edit(moved))
                .await
        ),
        Some(ErrorKind::InvalidRequest)
    );

    let view = board.get(goal.id).await;
    assert_eq!(view.children.get(&TicketStatus::Ready), Some(&1));
    // A goal closes without criteria.
    let closed = board.status(goal.id, StatusChange::Done).await;
    assert!(matches!(closed, Reply::Ticket(_)), "{closed:?}");
}

#[tokio::test]
async fn a_reopened_prerequisite_makes_its_ready_dependents_wait_again() {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = board(profile.path(), workspace.path()).await;
    let draft = view(board.open(board.draft("Draft chapter")).await).ticket;
    view(board.status(draft.id, StatusChange::Done).await);
    let mut proofread = board.draft("Proofread chapter");
    proofread.depends_on = [draft.id].into();
    let proofread = view(board.open(proofread).await).ticket;
    assert_eq!(proofread.status, TicketStatus::Ready);

    view(board.status(draft.id, StatusChange::Reopen).await);
    let waiting = board.get(proofread.id).await;
    assert_eq!(waiting.ticket.status, TicketStatus::Waiting);
    assert_eq!(
        waiting.ticket.waiting,
        Some(WaitingOn::Tickets([draft.id].into()))
    );
    assert_eq!(waiting.ticket.revision, proofread.revision + 1);
    assert_eq!(waiting.recent[0].by, Actor::Gateway);
    // Closing it again releases the dependent once more.
    view(board.status(draft.id, StatusChange::Done).await);
    assert_eq!(
        board.get(proofread.id).await.ticket.status,
        TicketStatus::Ready
    );
}

#[tokio::test]
async fn disabled_or_unstaffed_agents_take_no_new_tickets_and_their_queues_show_why() {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = board(profile.path(), workspace.path()).await;
    hire(&board.gateway, board.project, "editor").await;
    let kept = view(board.open(board.draft("Kept")).await).ticket;
    let mut theirs = board.draft("Theirs");
    theirs.owner = Party::Agent("editor".into());
    let theirs = view(board.open(theirs).await).ticket;

    // Waiting on the user, then reassigned to another agent: the trail says
    // it was assigned there, not resumed.
    view(
        board
            .status(kept.id, StatusChange::Wait(WaitingOn::User))
            .await,
    );
    let revision = board.get(kept.id).await.ticket.revision;
    let moved = view(
        board
            .change(
                kept.id,
                Some(revision),
                TicketChange::Assign {
                    to: Party::Agent("editor".into()),
                },
            )
            .await,
    )
    .ticket;
    assert_eq!(moved.status, TicketStatus::Ready);
    let Reply::TicketTrail(trail) =
        send(&board.gateway, Command::TicketTrail { id: kept.id }).await
    else {
        panic!("no trail");
    };
    let last = trail.steps.last().unwrap();
    assert_eq!(
        (&last.holder, last.how),
        (&Party::Agent("editor".into()), Arrival::Assigned)
    );

    // Disable writer: it takes no new tickets.
    let Reply::Agent(writer) = send(
        &board.gateway,
        Command::Agent {
            id: board.agent.clone(),
        },
    )
    .await
    else {
        panic!("agent unavailable");
    };
    let mut disabled = writer.definition.clone();
    disabled.disabled = true;
    let saved = send(
        &board.gateway,
        Command::SaveAgent {
            draft: disabled,
            expected_digest: Some(writer.digest.clone()),
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    assert_eq!(
        kind(board.open(board.draft("New")).await),
        Some(ErrorKind::Conflict)
    );
    assert_eq!(
        kind(
            board
                .change(
                    theirs.id,
                    Some(theirs.revision),
                    TicketChange::Assign {
                        to: Party::Agent(board.agent.clone()),
                    },
                )
                .await
        ),
        Some(ErrorKind::Conflict)
    );

    // Unstaff editor: its Ready tickets show as waiting on its staffing,
    // still assigned to it.
    let Reply::Snapshot(snapshot) = send(&board.gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let record = snapshot
        .staffing
        .iter()
        .find(|s| s.agent == "editor")
        .unwrap()
        .clone();
    assert_eq!(
        send(&board.gateway, Command::RemoveStaffing { expected: record }).await,
        Reply::Ok
    );
    let Reply::AgentQueue(queue) = send(
        &board.gateway,
        Command::AgentQueue {
            agent: "editor".into(),
        },
    )
    .await
    else {
        panic!("no queue");
    };
    assert!(queue.ready.is_empty());
    let blocked: Vec<(Id, Option<AgentBlock>)> = queue
        .waiting
        .iter()
        .map(|w| (w.ticket.id, w.blocked))
        .collect();
    assert_eq!(blocked.len(), 2);
    assert!(blocked.contains(&(theirs.id, Some(AgentBlock::NotStaffed))));
    assert!(blocked.contains(&(kept.id, Some(AgentBlock::NotStaffed))));

    // Unstaffed, editor still cannot be deleted while it holds open
    // tickets: a later agent with its id would inherit them.
    async fn digest(gateway: &Gateway) -> String {
        let Reply::Agent(agent) = send(
            gateway,
            Command::Agent {
                id: "editor".into(),
            },
        )
        .await
        else {
            panic!("agent unavailable");
        };
        agent.digest
    }
    let delete = |digest: String| {
        send(
            &board.gateway,
            Command::DeleteAgent {
                id: "editor".into(),
                expected_digest: digest,
            },
        )
    };
    let refused = delete(digest(&board.gateway).await).await;
    assert_eq!(kind(refused), Some(ErrorKind::Conflict));
    // Once one is cancelled and the other reassigned, it can be.
    view(
        board
            .status(theirs.id, StatusChange::Cancel { reason: nonce() })
            .await,
    );
    let revision = board.get(kept.id).await.ticket.revision;
    view(
        board
            .change(
                kept.id,
                Some(revision),
                TicketChange::Assign { to: Party::User },
            )
            .await,
    );
    assert_eq!(delete(digest(&board.gateway).await).await, Reply::Ok);
}

/// Closing a ticket ends what was lent for it in the vault, and only that
/// (AUTH-085); a ticket that stays open keeps its leases.
#[cfg(unix)]
#[tokio::test]
async fn closing_a_ticket_ends_the_leases_lent_for_it() {
    use a206_broker::{Client, Reply as BrokerReply, Request as BrokerRequest, Role, WireSecret};
    use a206_vault::{
        AccessPolicy, AgentEntry, AgentLevel, AgentList, CredentialKind, CredentialMeta, Lease,
        LeaseEnd, LeaseState, LeaseTerms,
    };
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = profile.path().to_owned();
    let serving = root.clone();
    let broker = tokio::spawn(async move { a206_broker::serve(&serving).await });
    let mut user = None;
    for _ in 0..500 {
        // A broker that could not start says why.
        if broker.is_finished() {
            broker.await.unwrap().unwrap();
            panic!("the broker stopped before serving");
        }
        if let Ok(client) = Client::connect(&root, Role::User).await {
            user = Some(client);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let mut user = user.expect("the broker never started");
    user.call(BrokerRequest::Unlock {
        password: WireSecret::new(nonce()),
        totp: None,
        create: true,
    })
    .await
    .unwrap();
    let origin = "https://api.example.test".to_owned();
    let name = nonce();
    user.call(BrokerRequest::PutCredential {
        name: name.clone(),
        meta: CredentialMeta {
            label: nonce(),
            kind: CredentialKind::ApiKey,
            policy: AccessPolicy::Always,
            description: None,
            disabled: false,
            destinations: vec![origin.clone()],
        },
        value: a206_broker::WireValue::Single(WireSecret::new(nonce())),
        replace: false,
    })
    .await
    .unwrap();
    user.call(BrokerRequest::SetAgentAccess { enabled: true })
        .await
        .unwrap();
    let BrokerReply::AgentList { incarnation, .. } = user
        .call(BrokerRequest::AgentList { name: name.clone() })
        .await
        .unwrap()
    else {
        panic!("no access list");
    };
    let entry = |level| AgentEntry {
        level,
        disabled: None,
    };
    user.call(BrokerRequest::SetAgentList {
        name: name.clone(),
        incarnation,
        expected: AgentList::new(),
        agents: AgentList::from([
            ("lead".to_owned(), entry(AgentLevel::Lend)),
            ("coder".to_owned(), entry(AgentLevel::Lease)),
        ]),
    })
    .await
    .unwrap();

    // The gateway holds the pairing; a second connection of this process
    // presents it to lend, as the gateway's lending tool will.
    let BrokerReply::GatewayPairing { token } =
        user.call(BrokerRequest::PairGateway).await.unwrap()
    else {
        panic!("no pairing");
    };
    let board = board(&root, workspace.path()).await;
    let mut lender = Client::connect(&root, Role::Gateway).await.unwrap();
    lender
        .call(BrokerRequest::GatewayAuth {
            token: WireSecret::new(token.expose().to_owned()),
        })
        .await
        .unwrap();
    let closing = view(board.open(board.draft("Closes")).await).ticket;
    let unpaired = view(board.open(board.draft("Closes unpaired")).await).ticket;
    let staying = view(board.open(board.draft("Stays open")).await).ticket;
    let now = a206_vault::unix_now();
    let mut lend = async |ticket: Id| match lender
        .call(BrokerRequest::Lend {
            lender: "lead".into(),
            terms: LeaseTerms {
                credential: name.clone(),
                recipient: "coder".into(),
                ticket,
                destinations: vec![origin.clone()],
                expires_at: now + 3600,
                max_uses: None,
                business_case: "run the ticket's checks".into(),
            },
            id: None,
        })
        .await
        .unwrap()
    {
        BrokerReply::Lease(lease) => lease.id,
        other => panic!("expected a lease, got {other:?}"),
    };
    let ends = lend(closing.id).await;
    let stays = lend(staying.id).await;
    let survives = lend(unpaired.id).await;

    let state = async |user: &mut Client, id| -> LeaseState {
        let BrokerReply::Leases(leases) = user.call(BrokerRequest::Leases).await.unwrap() else {
            panic!("no leases");
        };
        let lease: &Lease = leases.iter().find(|lease| lease.id == id).unwrap();
        lease.state
    };

    // A ticket closed while the gateway cannot reach the vault keeps its
    // lease for now (no use names a closed ticket), but cannot reopen
    // until the lease has ended.
    let cancel = StatusChange::Cancel {
        reason: "not needed".into(),
    };
    let cancelled = board.status(unpaired.id, cancel.clone()).await;
    assert_eq!(view(cancelled).ticket.status, TicketStatus::Cancelled);
    assert_eq!(state(&mut user, survives).await, LeaseState::Live);
    // Refused as unavailable, the gateway having no pairing to reach the
    // vault with.
    assert_eq!(
        kind(board.status(unpaired.id, StatusChange::Reopen).await),
        Some(ErrorKind::Unavailable)
    );
    assert_eq!(
        board.get(unpaired.id).await.ticket.status,
        TicketStatus::Cancelled
    );
    assert_eq!(
        send(
            &board.gateway,
            Command::PairBroker {
                pairing: a206_core::BrokerPairing::new(token.expose().to_owned()),
            },
        )
        .await,
        Reply::Ok
    );
    let reopened = board.status(unpaired.id, StatusChange::Reopen).await;
    assert_eq!(view(reopened).ticket.status, TicketStatus::Ready);
    assert!(matches!(
        state(&mut user, survives).await,
        LeaseState::Revoked {
            by: LeaseEnd::TicketClosed,
            ..
        }
    ));

    // A comment closes nothing; cancelling does.
    assert!(matches!(
        board
            .change(closing.id, None, TicketChange::Comment("first pass".into()))
            .await,
        Reply::Ticket(_)
    ));
    assert_eq!(state(&mut user, ends).await, LeaseState::Live);
    let cancelled = board.status(closing.id, cancel).await;
    assert_eq!(view(cancelled).ticket.status, TicketStatus::Cancelled);
    assert!(matches!(
        state(&mut user, ends).await,
        LeaseState::Revoked {
            by: LeaseEnd::TicketClosed,
            ..
        }
    ));
    assert_eq!(state(&mut user, stays).await, LeaseState::Live);

    // Its leases ended when it closed, so it reopens without the vault.
    user.call(BrokerRequest::Lock).await.unwrap();
    let reopened = board.status(closing.id, StatusChange::Reopen).await;
    assert_eq!(view(reopened).ticket.status, TicketStatus::Ready);
    user.call(BrokerRequest::Shutdown).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), broker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// A manager lends through its credential tools for the ticket it works
/// on (AUTH-085, AUTH-090): only to agents of this gateway, never outside a
/// ticket, and the lease ends when the ticket closes.
#[cfg(unix)]
#[tokio::test]
async fn a_manager_lends_for_its_ticket_through_its_tools() {
    use a206_broker::{Client, Reply as BrokerReply, Request as BrokerRequest, Role, WireSecret};
    use a206_core::Capability;
    use a206_runtime::{
        credential_tool::{
            ACCESS, CredentialHost, DELETE, DESTINATIONS, GENERATE, LEASES, LEND, LIST, REVOKE,
            ROTATE, STORE,
        },
        tools::{ToolHost, ToolRequest, ToolScope},
    };
    use a206_vault::{
        AccessPolicy, AgentCredential, AgentEntry, AgentLevel, AgentList, CredentialKind,
        CredentialMeta, Lease, LeaseEnd, LeaseState,
    };
    use serde_json::{Value, json};
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = profile.path().to_owned();
    let board = board(&root, workspace.path()).await;
    let host = CredentialHost::new(board.gateway.lending());
    let ticket = view(board.open(board.draft("Needs a deploy key")).await).ticket;
    let scope = |capabilities: &[Capability], ticket: Option<Id>| ToolScope {
        thread: Id::new_v4(),
        workspace: None,
        capabilities: capabilities.iter().copied().collect(),
        programs: vec![],
        folders: vec![],
        folder_expiries: vec![],
        agent: Some(board.agent.clone()),
        ticket,
    };
    let manager = scope(&[Capability::ManageCredentials], Some(ticket.id));
    // Without a vault there is nothing to lend, so nothing is offered.
    assert!(host.list(&manager).await.tools.is_empty());

    let serving = root.clone();
    let broker = tokio::spawn(async move { a206_broker::serve(&serving).await });
    let mut user = None;
    for _ in 0..500 {
        if broker.is_finished() {
            broker.await.unwrap().unwrap();
            panic!("the broker stopped before serving");
        }
        if let Ok(client) = Client::connect(&root, Role::User).await {
            user = Some(client);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let mut user = user.expect("the broker never started");
    user.call(BrokerRequest::Unlock {
        password: WireSecret::new(nonce()),
        totp: None,
        create: true,
    })
    .await
    .unwrap();
    let origin = "https://api.example.test".to_owned();
    let name = nonce();
    user.call(BrokerRequest::PutCredential {
        name: name.clone(),
        meta: CredentialMeta {
            label: nonce(),
            kind: CredentialKind::ApiKey,
            policy: AccessPolicy::Always,
            description: None,
            disabled: false,
            destinations: vec![origin.clone()],
        },
        value: a206_broker::WireValue::Single(WireSecret::new(nonce())),
        replace: false,
    })
    .await
    .unwrap();
    let BrokerReply::AgentList { incarnation, .. } = user
        .call(BrokerRequest::AgentList { name: name.clone() })
        .await
        .unwrap()
    else {
        panic!("no access list");
    };
    user.call(BrokerRequest::SetAgentAccess { enabled: true })
        .await
        .unwrap();
    let recipient = "coder".to_owned();
    hire(&board.gateway, board.project, &recipient).await;
    let entry = |level| AgentEntry {
        level,
        disabled: None,
    };
    user.call(BrokerRequest::SetAgentList {
        name: name.clone(),
        incarnation,
        expected: AgentList::new(),
        agents: AgentList::from([
            (board.agent.clone(), entry(AgentLevel::Lend)),
            (recipient.clone(), entry(AgentLevel::Lease)),
        ]),
    })
    .await
    .unwrap();
    let BrokerReply::GatewayPairing { token } =
        user.call(BrokerRequest::PairGateway).await.unwrap()
    else {
        panic!("no pairing");
    };
    assert_eq!(
        send(
            &board.gateway,
            Command::PairBroker {
                pairing: a206_core::BrokerPairing::new(token.expose().to_owned()),
            },
        )
        .await,
        Reply::Ok
    );

    // Offered to a manager, never to a specialist (RUN-025).
    let offered: BTreeSet<String> = host
        .list(&manager)
        .await
        .tools
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(
        offered,
        [
            LEND,
            LEASES,
            REVOKE,
            ACCESS,
            GENERATE,
            ROTATE,
            DESTINATIONS,
            DELETE,
            STORE
        ]
        .map(str::to_owned)
        .into()
    );
    let coder = scope(&[Capability::UseSecret], Some(ticket.id));
    let offered: Vec<String> = host
        .list(&coder)
        .await
        .tools
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(offered, [LIST]);

    let call = async |scope: &ToolScope, name: &str, arguments: Value| {
        host.call(
            scope,
            ToolRequest {
                call: nonce(),
                name: name.into(),
                arguments: arguments.as_object().cloned().unwrap(),
                approved: true,
            },
        )
        .await
        .map(|output| serde_json::from_str::<Value>(&output.text).unwrap())
    };
    let lend = |to: &str| {
        json!({
            "credential": name,
            "recipient": to,
            "destinations": [origin],
            "hours": 2,
            "business_case": "run the release checks",
        })
    };
    // The grant is checked again on each call.
    let refused = call(&coder, LEND, lend(&recipient)).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::PermissionDenied);
    let refused = call(&manager, LIST, json!({})).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::PermissionDenied);
    // Each agent sees what it may use now, never a value (AUTH-084): the
    // coder, listed only `lease`, sees nothing until it holds a lease.
    let mut coders = scope(&[Capability::UseSecret], Some(ticket.id));
    coders.agent = Some(recipient.clone());
    let sees = async |scope: &ToolScope| -> Vec<AgentCredential> {
        let listed = call(scope, LIST, json!({})).await.unwrap();
        assert_eq!(listed["more"], json!(false));
        serde_json::from_value(listed["credentials"].clone()).unwrap()
    };
    assert!(sees(&coders).await.is_empty());
    let lead = sees(&coder).await;
    assert_eq!(lead.len(), 1);
    assert_eq!(
        (lead[0].name.as_str(), lead[0].level),
        (name.as_str(), Some(AgentLevel::Lend))
    );
    // A lease names one ticket, so a conversation working none lends nothing.
    let refused = call(
        &scope(&[Capability::ManageCredentials], None),
        LEND,
        lend(&recipient),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.kind, ErrorKind::PermissionDenied);
    // Only to agents of this gateway.
    let refused = call(&manager, LEND, lend("stranger")).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::NotFound);

    let lent = call(&manager, LEND, lend(&recipient)).await.unwrap();
    let lease: Lease = serde_json::from_value(lent["lease"].clone()).unwrap();
    assert_eq!(lease.lender, board.agent);
    assert_eq!(lease.terms.ticket, ticket.id);
    assert_eq!(lease.state, LeaseState::Live);
    let held = sees(&coders).await;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].level, None);
    assert_eq!(held[0].destinations, std::slice::from_ref(&origin));
    assert_eq!(held[0].leases[0].id, lease.id);
    let listed = call(&manager, LEASES, json!({})).await.unwrap();
    let listed: Vec<Lease> = serde_json::from_value(listed["leases"].clone()).unwrap();
    assert_eq!(listed, vec![lease.clone()]);
    call(&manager, REVOKE, json!({"lease": lease.id.to_string()}))
        .await
        .unwrap();
    let state = async |user: &mut Client, id| -> LeaseState {
        let BrokerReply::Leases(leases) = user.call(BrokerRequest::Leases).await.unwrap() else {
            panic!("no leases");
        };
        leases.iter().find(|lease| lease.id == id).unwrap().state
    };
    assert!(matches!(
        state(&mut user, lease.id).await,
        LeaseState::Revoked {
            by: LeaseEnd::Lender,
            ..
        }
    ));

    // A manager switches only its team's access (AUTH-097, AGT-095).
    let access =
        |enabled: bool| json!({"agent": recipient, "enabled": enabled, "reason": "ticket paused"});
    let refused = call(&manager, ACCESS, access(false)).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::PermissionDenied);
    let Reply::Agent(writer) = send(
        &board.gateway,
        Command::Agent {
            id: board.agent.clone(),
        },
    )
    .await
    else {
        panic!("agent unavailable");
    };
    let mut leading = writer.definition.clone();
    leading.routes = vec![recipient.clone()];
    let saved = send(
        &board.gateway,
        Command::SaveAgent {
            draft: leading,
            expected_digest: Some(writer.digest.clone()),
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    let refused = call(&coder, ACCESS, access(false)).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::PermissionDenied);
    let mut own = access(false);
    own["agent"] = json!(board.agent);
    let refused = call(&manager, ACCESS, own).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::PermissionDenied);
    let off = call(&manager, ACCESS, access(false)).await.unwrap();
    assert_eq!(off["changed"], json!([name]));
    let list = async |user: &mut Client| -> AgentList {
        let BrokerReply::AgentList { agents, .. } = user
            .call(BrokerRequest::AgentList { name: name.clone() })
            .await
            .unwrap()
        else {
            panic!("no access list");
        };
        agents
    };
    assert!(list(&mut user).await[&recipient].disabled.is_some());
    let on = call(&manager, ACCESS, access(true)).await.unwrap();
    assert_eq!(on["changed"], json!([name]));
    assert!(list(&mut user).await[&recipient].disabled.is_none());

    // Closing the ticket ends what was lent for it, and nothing more is.
    let again = call(&manager, LEND, lend(&recipient)).await.unwrap();
    let again: Lease = serde_json::from_value(again["lease"].clone()).unwrap();
    let cancelled = board
        .status(ticket.id, StatusChange::Cancel { reason: nonce() })
        .await;
    assert_eq!(view(cancelled).ticket.status, TicketStatus::Cancelled);
    assert!(matches!(
        state(&mut user, again.id).await,
        LeaseState::Revoked {
            by: LeaseEnd::TicketClosed,
            ..
        }
    ));
    let refused = call(&manager, LEND, lend(&recipient)).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::PermissionDenied);

    user.call(BrokerRequest::Shutdown).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), broker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

/// What the user has to act on is in every snapshot, so a client's inbox
/// needs to ask for nothing else (TKT-070).
#[tokio::test]
async fn a_snapshot_names_the_tickets_the_user_is_to_act_on() {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let board = board(profile.path(), workspace.path()).await;
    let for_user = async || {
        let Reply::Snapshot(snapshot) = send(&board.gateway, Command::Snapshot).await else {
            panic!("expected a snapshot");
        };
        let tickets = snapshot.user_tickets.iter();
        tickets.map(|ticket| ticket.id).collect::<BTreeSet<_>>()
    };
    let open = async |change: fn(&mut TicketDraft)| {
        let mut draft = board.draft(&nonce());
        change(&mut draft);
        view(board.open(draft).await).ticket.id
    };
    let mine = |draft: &mut TicketDraft| draft.owner = Party::User;
    let theirs = open(|_| {}).await;
    let task = open(mine).await;
    // Parked, a goal its child tickets carry, and one that waits for them.
    open(|draft| (draft.owner, draft.backlog) = (Party::User, true)).await;
    open(|draft| (draft.owner, draft.kind) = (Party::User, TicketKind::Goal)).await;
    let blocked = open(mine).await;
    let wait = StatusChange::Wait(WaitingOn::Tickets([task].into()));
    view(board.status(blocked, wait).await);
    assert_eq!(for_user().await, [task].into());

    // An agent's ticket is the user's while it waits for them.
    let wait = StatusChange::Wait(WaitingOn::User);
    view(board.status(theirs, wait).await);
    assert_eq!(for_user().await, [task, theirs].into());
    view(board.status(theirs, StatusChange::Ready).await);
    view(board.status(task, StatusChange::Done).await);
    assert_eq!(for_user().await, [blocked].into(), "it waits no more");
    // The state the gateway stores holds none of them.
    assert!(board.gateway.snapshot().unwrap().user_tickets.is_empty());
}
