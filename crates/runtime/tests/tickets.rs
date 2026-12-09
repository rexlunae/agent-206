//! Tickets through the gateway's typed commands (docs/spec/tickets.md).
use a206_core::{
    AgentDraft, Command, ErrorKind, Function, Id, Reply, Staffing, ToolBudget,
    tickets::{
        Actor, Arrival, Link, Party, StatusChange, TicketChange, TicketDraft, TicketEdit,
        TicketEvent, TicketKind, TicketPriority, TicketQuery, TicketStatus, TicketView, WaitingOn,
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
            root: workspace.to_string_lossy().into_owned(),
        },
    )
    .await
    else {
        panic!("project creation failed");
    };
    let agent = "writer".to_owned();
    let saved = send(
        &gateway,
        Command::SaveAgent {
            draft: AgentDraft {
                id: agent.clone(),
                name: nonce(),
                role: nonce(),
                personality: None,
                function: Function::Code,
                instructions: String::new(),
                model: None,
                helper_models: vec![],
                capabilities: None,
                routes: vec![],
                reviewers: vec![],
                skills: vec![],
                max_active: 2,
                accepts_from: vec![],
                avatar: None,
                disabled: false,
            },
            expected_digest: None,
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    let staffed = send(
        &gateway,
        Command::SetStaffing {
            staffing: Staffing {
                agent: agent.clone(),
                project: project.id,
                capabilities: BTreeSet::new(),
                tool_permissions: Default::default(),
                budget: ToolBudget::default(),
                daily_tokens: None,
                default: true,
            },
            expected: None,
        },
    )
    .await;
    assert_eq!(staffed, Reply::Ok);
    Board {
        gateway,
        project: project.id,
        agent,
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
