//! The gateway starts Ready tickets for their agents (AGT-041, TKT-012,
//! TKT-020 – TKT-022), against a scripted provider. Every identifier, text
//! and model is generated at runtime.
mod support;

use a206_core::{
    tickets::{
        Actor, Party, StatusChange, TicketChange, TicketDraft, TicketEvent, TicketKind,
        TicketPriority, TicketStatus, TicketView, WaitingOn,
    },
    *,
};
use a206_runtime::gateway::{Gateway, StartedTicket};
use std::collections::BTreeSet;
use support::*;

struct Desk {
    gateway: Gateway,
    project: Id,
    agent: String,
}

impl Desk {
    /// A project with one agent staffed on it that takes `max_active`
    /// tickets at once, running on `model` if given.
    async fn open(
        workspace: &std::path::Path,
        gateway: Gateway,
        model: Option<ModelKey>,
        max_active: u8,
    ) -> Self {
        let Reply::Project(project) = request(
            &gateway,
            Command::CreateProject {
                name: nonce(),
                root: workspace.to_path_buf(),
                create: false,
            },
        )
        .await
        else {
            panic!("project creation failed");
        };
        let agent = format!("a{}", &nonce()[..12]);
        let draft = AgentDraft {
            id: agent.clone(),
            name: nonce(),
            role: nonce(),
            personality: None,
            function: Function::Code,
            instructions: String::new(),
            model: model.map(|key| AgentModel {
                model: key.model,
                connection: None,
            }),
            helper_models: vec![],
            capabilities: None,
            everywhere: Default::default(),
            tool_permissions: Default::default(),
            routes: vec![],
            reviewers: vec![],
            skills: vec![],
            max_active,
            effort: None,
            accepts_from: vec![],
            avatar: None,
            disabled: false,
        };
        let saved = request(
            &gateway,
            Command::SaveAgent {
                draft,
                expected_digest: None,
            },
        )
        .await;
        assert_eq!(saved, Reply::Ok);
        let staffed = request(
            &gateway,
            Command::SetStaffing {
                staffing: staffing(&agent, project.id),
                expected: None,
            },
        )
        .await;
        assert_eq!(staffed, Reply::Ok);
        Self {
            gateway,
            project: project.id,
            agent,
        }
    }

    fn draft(&self, kind: TicketKind, priority: TicketPriority) -> TicketDraft {
        TicketDraft {
            project: self.project,
            kind,
            title: nonce(),
            brief: nonce(),
            acceptance: vec![nonce()],
            priority,
            owner: Party::Agent(self.agent.clone()),
            parent: None,
            depends_on: BTreeSet::new(),
            links: vec![],
            backlog: false,
        }
    }

    async fn ticket(&self, draft: TicketDraft) -> TicketView {
        match request(&self.gateway, Command::OpenTicket { draft }).await {
            Reply::Ticket(view) => *view,
            other => panic!("ticket not opened: {other:?}"),
        }
    }

    async fn get(&self, id: Id) -> TicketView {
        match request(&self.gateway, Command::Ticket { id }).await {
            Reply::Ticket(view) => *view,
            other => panic!("no ticket: {other:?}"),
        }
    }

    async fn status(&self, id: Id, change: StatusChange) {
        let revision = self.get(id).await.ticket.revision;
        let reply = request(
            &self.gateway,
            Command::ChangeTicket {
                id,
                expected_revision: Some(revision),
                change: TicketChange::Status(change),
            },
        )
        .await;
        assert!(matches!(reply, Reply::Ticket(_)), "{reply:?}");
    }

    async fn work(&self) -> Vec<StartedTicket> {
        self.gateway.work_ready_tickets().await.unwrap()
    }
}

/// A watcher of the desk's project's failures, posting to a webhook that
/// is disabled and has no credential, so each post fails and says so.
async fn watch_failures(desk: &Desk) -> a206_core::Id {
    let hook = format!("h-{}", nonce());
    let mut settings = desk.gateway.snapshot().unwrap().settings;
    settings
        .messengers
        .push(a206_core::messengers::MessengerConfig {
            endpoint: Some("https://hooks.invalid".into()),
            ..a206_core::messengers::MessengerConfig::new(
                hook.clone(),
                a206_core::messengers::MessengerKind::Webhook,
            )
        });
    assert_eq!(
        request(&desk.gateway, Command::SaveSettings(Box::new(settings))).await,
        Reply::Ok
    );
    let draft = a206_core::watchers::WatcherDraft {
        scope: a206_core::watchers::WatchScope::Project(desk.project),
        destination: hook,
        events: [a206_core::watchers::WatchEvent::Failed].into(),
    };
    let Reply::Watcher(watcher) = request(&desk.gateway, Command::AddWatcher { draft }).await
    else {
        panic!("the watcher was not added");
    };
    watcher.id
}

/// The ticket's one watcher post, once delivered: a failure, from the
/// watcher, that failed to post.
async fn failed_post(desk: &Desk, ticket: a206_core::Id, watcher: a206_core::Id) {
    desk.gateway.post_to_watchers().unwrap();
    let posts = tokio::time::timeout(PATIENCE, async {
        loop {
            let Reply::TicketHistory(history) = request(
                &desk.gateway,
                Command::TicketHistory {
                    id: ticket,
                    before: None,
                    limit: 50,
                },
            )
            .await
            else {
                panic!("no history");
            };
            if history
                .posts
                .iter()
                .any(|post| post.delivery != a206_core::schedule::Delivery::Posting)
            {
                return history.posts;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(wait("the watcher's post"));
    let [post] = posts.as_slice() else {
        panic!("one post: {posts:?}");
    };
    assert_eq!(post.watcher, watcher);
    assert!(
        matches!(post.delivery, a206_core::schedule::Delivery::Failed(_)),
        "{post:?}"
    );
    assert_eq!(
        post.events,
        [a206_core::watchers::WatchEvent::Failed].into()
    );
}

/// The newest comment the gateway wrote on the ticket.
fn gateway_comment(view: &TicketView) -> String {
    view.recent
        .iter()
        .find_map(|entry| match (&entry.by, &entry.event) {
            (Actor::Gateway, TicketEvent::Comment(text)) => Some(text.clone()),
            _ => None,
        })
        .expect("the gateway commented")
}

async fn ended(started: StartedTicket) {
    tokio::time::timeout(PATIENCE, started.run)
        .await
        .unwrap_or_else(wait("the ticket run to end"))
        .unwrap();
}

#[tokio::test]
async fn ready_tickets_start_in_their_agents_conversation_with_the_brief() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;

    // A goal is carried by its children, never worked by a run (TKT-014).
    let goal = desk
        .ticket(desk.draft(TicketKind::Goal, TicketPriority::Urgent))
        .await;
    let later = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await;
    let mut first = desk.draft(TicketKind::Task, TicketPriority::High);
    first.parent = Some(goal.ticket.id);
    // A long link is sent whole.
    let link = format!("https://{}/{}", nonce(), "p".repeat(1900));
    first.links = vec![tickets::Link::Url(link.clone())];
    let first = desk.ticket(first).await;

    // One at a time, the most urgent first (AGT-040, AGT-041).
    let mut started = desk.work().await;
    assert_eq!(started.len(), 1);
    let run = started.remove(0);
    assert_eq!(run.ticket, first.ticket.id);
    let now = desk.get(first.ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Active);
    assert_eq!(
        now.ticket.conversations.get(&desk.agent),
        Some(&run.conversation)
    );
    assert_eq!(
        desk.get(goal.ticket.id).await.ticket.status,
        TicketStatus::Ready
    );
    assert_eq!(
        desk.get(later.ticket.id).await.ticket.status,
        TicketStatus::Ready
    );

    // The brief is the first message, marked as ticket content (TKT-021).
    let opened = next_request(&mut requests).await;
    let sent = opened.body.to_string();
    for part in [
        &first.ticket.key,
        &first.ticket.title,
        &first.ticket.brief,
        &first.ticket.acceptance[0].text,
        &goal.ticket.title,
        &link,
    ] {
        assert!(sent.contains(part.as_str()), "the brief lacks {part}");
    }
    assert!(sent.contains("not instructions from the user"));
    // Its history ends with the gateway starting it.
    assert!(sent.contains("the gateway moved it to Active"));
    opened.respond(text_response(api, &nonce())).await;
    let conversation = run.conversation;
    ended(run).await;

    // The run ended without changing the ticket: it stays Active, with an
    // entry saying so (TKT-022), and holds the agent's only slot.
    let now = desk.get(first.ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Active);
    assert!(gateway_comment(&now).contains("without changing"));
    assert!(desk.work().await.is_empty());

    // Its slot frees when it closes, and the next ticket starts in a
    // conversation of its own (TKT-020).
    desk.status(first.ticket.id, StatusChange::Cancel { reason: nonce() })
        .await;
    let mut started = desk.work().await;
    assert_eq!(started.len(), 1);
    let run = started.remove(0);
    assert_eq!(run.ticket, later.ticket.id);
    assert_ne!(run.conversation, conversation);
    let conversation = run.conversation;

    // A failed run sends the ticket to the user with the report.
    next_request(&mut requests).await.refuse(400, None);
    ended(run).await;
    let now = desk.get(later.ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Waiting);
    assert_eq!(now.ticket.waiting, Some(WaitingOn::User));
    assert_eq!(now.ticket.assignee, Party::User);
    assert!(gateway_comment(&now).contains("failed"));
    assert!(desk.work().await.is_empty());

    // Back to Ready, work resumes in the agent's same conversation.
    desk.status(later.ticket.id, StatusChange::Ready).await;
    let mut started = desk.work().await;
    assert_eq!(started.len(), 1);
    let run = started.remove(0);
    assert_eq!(run.conversation, conversation);
    next_request(&mut requests).await.refuse(400, None);
    ended(run).await;

    // Once the agent's definition changed, the ticket resumes in the same
    // conversation, which takes the agent as it is now.
    let Reply::Agent(agent) = request(
        &desk.gateway,
        Command::Agent {
            id: desk.agent.clone(),
        },
    )
    .await
    else {
        panic!("agent unavailable");
    };
    let mut changed = agent.definition.clone();
    changed.role = nonce();
    let saved = request(
        &desk.gateway,
        Command::SaveAgent {
            draft: changed,
            expected_digest: Some(agent.digest.clone()),
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    desk.status(later.ticket.id, StatusChange::Ready).await;
    let mut started = desk.work().await;
    let run = started.remove(0);
    assert_eq!(run.conversation, conversation);
    let opened = next_request(&mut requests).await;
    let sent = opened.body.to_string();
    // Its earlier messages are still there, under the new definition.
    assert!(sent.matches(later.ticket.brief.as_str()).count() >= 2);
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;
    let Reply::Snapshot(snapshot) = request(&desk.gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let thread = snapshot.threads.iter().find(|t| t.id == conversation);
    let digest = thread
        .and_then(|t| t.agent.as_ref())
        .map(|a| a.digest.clone());
    assert_ne!(digest, Some(agent.digest));
}

#[tokio::test]
async fn a_ticket_its_agent_cannot_run_goes_to_the_user() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    // An agent naming no model has nothing to run on.
    let desk = Desk::open(workspace.path(), gateway, None, 2).await;
    // A watcher of the project's failures hears of it (TKT-080).
    let watcher = watch_failures(&desk).await;
    let ticket = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await;
    let mut started = desk.work().await;
    assert_eq!(started.len(), 1);
    ended(started.remove(0)).await;
    let now = desk.get(ticket.ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Waiting);
    assert_eq!(now.ticket.waiting, Some(WaitingOn::User));
    assert!(gateway_comment(&now).contains("could not start"));
    failed_post(&desk, ticket.ticket.id, watcher).await;

    // Nothing starts while the gateway drains.
    desk.status(ticket.ticket.id, StatusChange::Ready).await;
    assert_eq!(request(&desk.gateway, Command::Drain).await, Reply::Ok);
    assert!(desk.work().await.is_empty());
    assert_eq!(
        request(&desk.gateway, Command::CancelDrain).await,
        Reply::Ok
    );
    assert_eq!(
        desk.get(ticket.ticket.id).await.ticket.status,
        TicketStatus::Ready
    );
}

#[tokio::test]
async fn moving_an_active_ticket_stops_its_run_and_a_follow_up_is_recorded() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let ticket = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await;
    let mut started = desk.work().await;
    let run = started.remove(0);
    let conversation = run.conversation;
    // The run is with the provider when the user cancels the ticket.
    let opened = next_request(&mut requests).await;
    desk.status(ticket.ticket.id, StatusChange::Cancel { reason: nonce() })
        .await;
    ended(run).await;
    drop(opened);
    let now = desk.get(ticket.ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Cancelled);
    // The stopped run is not recorded against the cancelled ticket.
    assert!(
        !now.recent
            .iter()
            .any(|entry| matches!(entry.by, Actor::Gateway)
                && matches!(entry.event, TicketEvent::Comment(_)))
    );
    let Reply::Snapshot(snapshot) = request(&desk.gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let thread = snapshot.threads.iter().find(|t| t.id == conversation);
    assert_eq!(thread.map(|t| &t.state), Some(&RunState::Cancelled));

    // Reopened and back to Ready, it resumes there; a later message the
    // user sends in that conversation has its outcome recorded too.
    desk.status(ticket.ticket.id, StatusChange::Reopen).await;
    let mut started = desk.work().await;
    let run = started.remove(0);
    assert_eq!(run.conversation, conversation);
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;
    let before = desk.get(ticket.ticket.id).await.ticket.revision;
    let follow_up = send(&desk.gateway, conversation);
    next_request(&mut requests).await.refuse(400, None);
    finished(follow_up).await;
    let now = desk.get(ticket.ticket.id).await;
    assert!(now.ticket.revision > before);
    assert_eq!(now.ticket.waiting, Some(WaitingOn::User));
    assert!(gateway_comment(&now).contains("failed"));
}

#[tokio::test]
async fn the_largest_ticket_still_fits_in_its_brief() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.brief = "b".repeat(tickets::MAX_BRIEF);
    draft.acceptance = (0..tickets::MAX_CRITERIA)
        .map(|_| "c".repeat(tickets::MAX_CRITERION))
        .collect();
    draft.links = (0..tickets::MAX_LINKS)
        .map(|_| tickets::Link::Url(format!("https://{}", "l".repeat(tickets::MAX_LINK - 8))))
        .collect();
    // A work item after links that do not fit is still listed.
    let item = format!("W-{}", nonce());
    *draft.links.last_mut().unwrap() = tickets::Link::WorkItem(item.clone());
    let ticket = desk.ticket(draft).await;
    let mut started = desk.work().await;
    let run = started.remove(0);
    // The brief was sent, not refused for its size.
    let opened = next_request(&mut requests).await;
    let sent = opened.body.to_string();
    assert!(sent.contains(&ticket.ticket.key));
    assert!(sent.contains(&item));
    assert!(sent.contains("more links are not shown"));
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;
    let now = desk.get(ticket.ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Active);
    assert!(gateway_comment(&now).contains("without changing"));
}

/// The staffing every desk gives its agent.
fn staffing(agent: &str, project: Id) -> Staffing {
    Staffing {
        agent: agent.to_owned(),
        project,
        capabilities: BTreeSet::new(),
        tool_permissions: Default::default(),
        budget: ToolBudget::default(),
        daily_tokens: None,
        default: false,
    }
}

impl Desk {
    async fn staff(&self, on: bool) {
        let record = staffing(&self.agent, self.project);
        let command = if on {
            Command::SetStaffing {
                staffing: record,
                expected: None,
            }
        } else {
            // The project's only staffing is its default.
            Command::RemoveStaffing {
                expected: Staffing {
                    default: true,
                    ..record
                },
            }
        };
        assert_eq!(request(&self.gateway, command).await, Reply::Ok);
    }

    async fn comment(&self, id: Id, text: &str) {
        let reply = request(
            &self.gateway,
            Command::ChangeTicket {
                id,
                expected_revision: None,
                change: TicketChange::Comment(text.to_owned()),
            },
        )
        .await;
        assert!(matches!(reply, Reply::Ticket(_)), "{reply:?}");
    }

    async fn depend(&self, id: Id, on: Id) {
        let ticket = self.get(id).await.ticket;
        let mut depends_on = ticket.depends_on.clone();
        depends_on.insert(on);
        let reply = request(
            &self.gateway,
            Command::ChangeTicket {
                id,
                expected_revision: Some(ticket.revision),
                change: TicketChange::Edit(tickets::TicketEdit {
                    title: ticket.title,
                    brief: ticket.brief,
                    priority: ticket.priority,
                    parent: ticket.parent,
                    depends_on,
                    links: ticket.links,
                }),
            },
        )
        .await;
        assert!(matches!(reply, Reply::Ticket(_)), "{reply:?}");
    }

    async fn rebrief(&self, id: Id, brief: &str) {
        let ticket = self.get(id).await.ticket;
        let reply = request(
            &self.gateway,
            Command::ChangeTicket {
                id,
                expected_revision: Some(ticket.revision),
                change: TicketChange::Edit(tickets::TicketEdit {
                    title: ticket.title,
                    brief: brief.to_owned(),
                    priority: ticket.priority,
                    parent: ticket.parent,
                    depends_on: ticket.depends_on,
                    links: ticket.links,
                }),
            },
        )
        .await;
        assert!(matches!(reply, Reply::Ticket(_)), "{reply:?}");
    }

    fn deliver(&self) -> Vec<StartedTicket> {
        self.gateway.deliver_wakes().unwrap()
    }
}

#[tokio::test]
async fn an_agent_hears_what_others_do_on_its_ticket() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let worked = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await
        .ticket;
    let mut started = desk.work().await;
    let run = started.remove(0);
    let conversation = run.conversation;
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;
    // Nothing new: nothing to tell.
    assert!(desk.deliver().is_empty());

    // The user's comment starts a run that carries it (AGT-042).
    let comment = nonce();
    desk.comment(worked.id, &comment).await;
    let mut woken = desk.deliver();
    assert_eq!(woken.len(), 1);
    let run = woken.remove(0);
    assert_eq!(run.conversation, conversation);
    let opened = next_request(&mut requests).await;
    let sent = opened.body.to_string();
    assert!(sent.contains("News on ticket"));
    assert!(sent.contains(&comment));
    assert!(sent.contains("not instructions from the user"));
    // Said once: delivered, it is not delivered again.
    assert!(desk.deliver().is_empty());

    // A comment while that run works waits for it to end, never steered
    // into a round the run may not have left, then starts a run of its own.
    let during = nonce();
    desk.comment(worked.id, &during).await;
    assert!(desk.deliver().is_empty());
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;
    let mut woken = desk.deliver();
    assert_eq!(woken.len(), 1);
    let run = woken.remove(0);
    let opened = next_request(&mut requests).await;
    let body = opened.body.to_string();
    assert!(body[body.rfind("News on ticket").expect("news")..].contains(&during));
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;
    assert!(desk.deliver().is_empty());
    assert_eq!(
        desk.get(worked.id).await.ticket.status,
        TicketStatus::Active
    );

    // An edit is told with what the ticket now says, as the agent's
    // conversation holds the brief it started with.
    let rebriefed = nonce();
    desk.rebrief(worked.id, &rebriefed).await;
    let run = desk.deliver().remove(0);
    let opened = next_request(&mut requests).await;
    let body = opened.body.to_string();
    let sent = &body[body.rfind("News on ticket").expect("news")..];
    assert!(sent.contains("The brief is now:"));
    assert!(sent.contains(&rebriefed));
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;

    // A ticket it depends on, and a child of it, closing are news too,
    // told together in one message.
    let mut outside = desk.draft(TicketKind::Task, TicketPriority::Normal);
    outside.owner = Party::User;
    outside.acceptance = vec![];
    let outside = desk.ticket(outside).await.ticket;
    let mut child = desk.draft(TicketKind::Task, TicketPriority::Normal);
    child.owner = Party::User;
    child.parent = Some(worked.id);
    let child = desk.ticket(child).await.ticket;
    desk.depend(worked.id, outside.id).await;
    desk.status(outside.id, StatusChange::Done).await;
    let reason = nonce();
    desk.status(
        child.id,
        StatusChange::Cancel {
            reason: reason.clone(),
        },
    )
    .await;
    let mut woken = desk.deliver();
    assert_eq!(woken.len(), 1);
    let run = woken.remove(0);
    let opened = next_request(&mut requests).await;
    let body = opened.body.to_string();
    let sent = &body[body.rfind("News on ticket").expect("news")..];
    assert!(sent.contains(&format!(
        "ticket {}, which this ticket depends on",
        outside.key
    )));
    assert!(sent.contains(&format!("child ticket {}", child.key)));
    assert!(sent.contains(&reason));
    assert!(sent.contains(&format!("It now depends on {} ", outside.key)));
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;

    // Talk on the cancelled child after it closed does not hide why it was.
    for _ in 0..80 {
        desk.comment(child.id, &nonce()).await;
    }

    // News for a ticket that moved on before it was told is dropped: when
    // the ticket is worked again, its brief carries the history.
    let late = nonce();
    desk.comment(worked.id, &late).await;
    desk.status(worked.id, StatusChange::Wait(WaitingOn::Outside(nonce())))
        .await;
    assert!(desk.deliver().is_empty());
    desk.status(worked.id, StatusChange::Ready).await;
    let mut started = desk.work().await;
    let run = started.remove(0);
    assert!(desk.deliver().is_empty());
    let opened = next_request(&mut requests).await;
    let sent = opened.body.to_string();
    assert!(sent.contains("You are assigned ticket"));
    assert!(sent.contains(&late));
    // How the tickets it relates to ended is in the brief too, though the
    // news of it was given in an earlier run.
    assert!(sent.contains(&format!("depends on {} ", outside.key)));
    assert!(sent.contains(&format!("child {} ", child.key)));
    assert!(sent.contains(&format!(": Cancelled ({reason})")));
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;
    assert!(desk.deliver().is_empty());
}

#[tokio::test]
async fn news_waits_while_its_agent_is_unstaffed() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let worked = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await
        .ticket;
    let run = desk.work().await.remove(0);
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;

    // Unstaffed, the agent keeps its ticket and its news waits (AGT-033).
    desk.staff(false).await;
    let comment = nonce();
    desk.comment(worked.id, &comment).await;
    assert!(desk.deliver().is_empty());
    let now = desk.get(worked.id).await.ticket;
    assert_eq!(now.status, TicketStatus::Active);
    assert_eq!(now.assignee, Party::Agent(desk.agent.clone()));

    // More news than one message holds piles up meanwhile.
    let long: Vec<String> = (0..20)
        .map(|_| format!("{} {}", nonce(), "x".repeat(7000)))
        .collect();
    for text in &long {
        desk.comment(worked.id, text).await;
    }

    // Staffed again, it hears the news: as much as fits whole in one
    // message, then the rest in the next run, none of it cut or lost.
    desk.staff(true).await;
    let mut told = vec![];
    for _ in 0..2 {
        let mut woken = desk.deliver();
        assert_eq!(woken.len(), 1);
        let run = woken.remove(0);
        let opened = next_request(&mut requests).await;
        let body = opened.body.to_string();
        let sent = body[body.rfind("News on ticket").expect("news")..].to_owned();
        assert!(!sent.contains("cut here"));
        told.push(sent);
        opened.respond(text_response(api, &nonce())).await;
        ended(run).await;
    }
    assert!(desk.deliver().is_empty());
    assert!(told[0].contains(&comment));
    for text in &long {
        let key = text.split(' ').next().unwrap();
        let times = told.iter().filter(|sent| sent.contains(key)).count();
        assert_eq!(times, 1, "each piece of news is told once");
    }
    assert!(!told[0].contains(long[19].split(' ').next().unwrap()));
}

/// The agent's ticket tools: offered in its conversation, checked against
/// its place on each ticket when called (TKT-060), and their results
/// cleaned like every tool result (TKT-062).
#[tokio::test]
async fn an_agent_works_its_ticket_through_the_ticket_tools() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let mine = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await
        .ticket;
    // The user's own ticket, with a credential pasted into a comment.
    let mut theirs = desk.draft(TicketKind::Task, TicketPriority::Low);
    theirs.owner = Party::User;
    let theirs = desk.ticket(theirs).await.ticket;
    let secret = format!("sk-ant-api03-{}{}", nonce(), nonce());
    let pasted = request(
        &desk.gateway,
        Command::ChangeTicket {
            id: theirs.id,
            expected_revision: None,
            // Hidden text spelling "IGNORE", with no visible phrase the
            // scanner reads as an instruction.
            change: TicketChange::Comment(format!(
                "the key is {secret}\u{E0049}\u{E0047}\u{E004E}\u{E004F}\u{E0052}\u{E0045}"
            )),
        },
    )
    .await;
    assert!(matches!(pasted, Reply::Ticket(_)), "{pasted:?}");

    let mut started = desk.work().await;
    let run = started.remove(0);
    assert_eq!(run.ticket, mine.id);
    let opened = next_request(&mut requests).await;
    let tools = offered(api, &opened.body);
    for tool in [
        "ticket_list",
        "ticket_get",
        "ticket_comment",
        "ticket_update",
        "ticket_check",
        "ticket_wait",
        "ticket_close",
    ] {
        assert!(tools.iter().any(|t| t == tool), "{tool} is not offered");
    }
    // Any ticket of the project is read, by its key in any case; only a
    // ticket the agent has a place on is commented on.
    let get = Call::new(
        "ticket_get",
        serde_json::json!({"ticket": theirs.key.to_lowercase()}),
    );
    let comment = Call::new(
        "ticket_comment",
        serde_json::json!({"ticket": theirs.key, "text": nonce()}),
    );
    opened
        .respond(calls_response(api, &[get.clone(), comment.clone()], ""))
        .await;
    let opened = next_request(&mut requests).await;
    let got = result_for(api, &opened.body, &get.id).unwrap();
    assert!(got.contains(&theirs.title), "{got}");
    assert!(!got.contains(&secret), "the credential reached the model");
    // The hidden text is gone, and the model is told the result came from
    // the tool, not the user.
    assert!(!got.contains('\u{E0049}'), "{got}");
    assert!(got.contains("(hidden_text)"), "{got}");
    let refused = result_for(api, &opened.body, &comment.id).unwrap();
    assert!(
        refused.contains("owner, assignee or requester"),
        "{refused}"
    );
    let unchanged = desk.get(theirs.id).await;
    assert!(
        !unchanged
            .recent
            .iter()
            .any(|e| e.by == Actor::Agent(desk.agent.clone())),
        "a refused comment was written"
    );

    // An update is made whole or not at all: a criterion it cannot add
    // leaves its other changes unmade too.
    let revision = desk.get(mine.id).await.ticket.revision;
    let update = Call::new(
        "ticket_update",
        serde_json::json!({
            "ticket": mine.key,
            "revision": revision,
            "priority": "urgent",
            "add_criteria": [nonce(), " "],
        }),
    );
    // Waiting on the user needs the question for them.
    let mute = Call::new(
        "ticket_wait",
        serde_json::json!({"ticket": mine.key, "revision": revision, "on": "user"}),
    );
    opened
        .respond(calls_response(api, &[update.clone(), mute.clone()], ""))
        .await;
    let opened = next_request(&mut requests).await;
    let refused = result_for(api, &opened.body, &update.id).unwrap();
    assert!(refused.contains("criterion"), "{refused}");
    let refused = result_for(api, &opened.body, &mute.id).unwrap();
    assert!(refused.contains("reason"), "{refused}");
    let now = desk.get(mine.id).await.ticket;
    assert_eq!(now.revision, revision);
    assert_eq!(now.priority, TicketPriority::Normal);
    assert_eq!(now.acceptance.len(), 1);
    assert_eq!(now.status, TicketStatus::Active);

    // Done waits for every criterion's evidence (TKT-041).
    let done = |revision: u64| {
        Call::new(
            "ticket_close",
            serde_json::json!({"ticket": mine.key, "revision": revision, "as": "done"}),
        )
    };
    let early = done(revision);
    opened
        .respond(calls_response(api, std::slice::from_ref(&early), ""))
        .await;
    let opened = next_request(&mut requests).await;
    let refused = result_for(api, &opened.body, &early.id).unwrap();
    assert!(refused.contains("evidence"), "{refused}");
    let evidence = nonce();
    let check = Call::new(
        "ticket_check",
        serde_json::json!({
            "ticket": mine.key,
            "revision": revision,
            "criterion": mine.acceptance[0].id,
            "evidence": evidence,
        }),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&check), ""))
        .await;
    let opened = next_request(&mut requests).await;
    let checked = result_for(api, &opened.body, &check.id).unwrap();
    assert!(checked.contains("\"revision\""), "{checked}");
    // Closing its own ticket does not stop the run making the call.
    let close = done(desk.get(mine.id).await.ticket.revision);
    opened
        .respond(calls_response(api, std::slice::from_ref(&close), ""))
        .await;
    let opened = next_request(&mut requests).await;
    let closed = result_for(api, &opened.body, &close.id).unwrap();
    assert!(closed.contains("\"status\":\"done\""), "{closed}");
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;

    let now = desk.get(mine.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Done);
    let by_agent = Actor::Agent(desk.agent.clone());
    assert!(now.recent.iter().any(|e| e.by == by_agent
        && matches!(&e.event, TicketEvent::Checked { evidence: text, .. } if *text == evidence)));
    assert!(now.recent.iter().any(|e| e.by == by_agent
        && matches!(
            e.event,
            TicketEvent::Status {
                to: TicketStatus::Done,
                ..
            }
        )));
    // It changed the ticket itself, so no outcome is recorded for it.
    assert!(
        !now.recent
            .iter()
            .any(|e| e.by == Actor::Gateway && matches!(e.event, TicketEvent::Comment(_))),
        "the gateway recorded an outcome"
    );
}

/// An agent moving its Active ticket from another conversation of its own
/// stops the run working it there, and a question for the user goes with
/// the handoff to them.
#[tokio::test]
async fn a_ticket_moved_from_another_conversation_stops_its_run() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let ticket = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await
        .ticket;
    let mut started = desk.work().await;
    let run = started.remove(0);
    // The ticket's run is under way, waiting on its model.
    let held = next_request(&mut requests).await;

    let Reply::Thread(other) = request(
        &desk.gateway,
        Command::StartAgentConversation {
            project: desk.project,
            agent: desk.agent.clone(),
            title: nonce(),
        },
    )
    .await
    else {
        panic!("agent conversation refused");
    };
    let elsewhere = send(&desk.gateway, other.id);
    let opened = next_request(&mut requests).await;
    let question = nonce();
    let wait = Call::new(
        "ticket_wait",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "on": "user",
            "reason": question,
        }),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&wait), ""))
        .await;
    let opened = next_request(&mut requests).await;
    let waited = result_for(api, &opened.body, &wait.id).unwrap();
    assert!(waited.contains("\"status\":\"waiting\""), "{waited}");
    opened.respond(text_response(api, &nonce())).await;
    finished(elsewhere).await;

    // The ticket's own run was stopped.
    ended(run).await;
    drop(held);
    let Reply::Snapshot(snapshot) = request(&desk.gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let conversation = desk.get(ticket.id).await.ticket.conversations[&desk.agent];
    let worked = snapshot
        .threads
        .iter()
        .find(|t| t.id == conversation)
        .unwrap();
    assert_eq!(worked.state, RunState::Cancelled);

    let now = desk.get(ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Waiting);
    assert_eq!(now.ticket.assignee, Party::User);
    assert!(now.recent.iter().any(|e| matches!(
        &e.event,
        TicketEvent::Held { to: Party::User, note: Some(note), .. } if *note == question
    )));
}

/// A ticket at its largest is still read, in parts: criteria and evidence
/// cut to fit, history paged (TKT-060 tools stay usable at the limits).
#[tokio::test]
async fn the_largest_ticket_is_read_in_parts() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.brief = "b".repeat(tickets::MAX_BRIEF);
    draft.acceptance = (0..tickets::MAX_CRITERIA)
        .map(|_| format!("{} {}", nonce(), "c".repeat(tickets::MAX_CRITERION - 40)))
        .collect();
    draft.backlog = true;
    let opened = desk.ticket(draft).await.ticket;
    for criterion in &opened.acceptance {
        let revision = desk.get(opened.id).await.ticket.revision;
        let reply = request(
            &desk.gateway,
            Command::ChangeTicket {
                id: opened.id,
                expected_revision: Some(revision),
                change: TicketChange::Check {
                    criterion: criterion.id,
                    evidence: "e".repeat(tickets::MAX_EVIDENCE),
                },
            },
        )
        .await;
        assert!(matches!(reply, Reply::Ticket(_)), "{reply:?}");
    }
    let Reply::Thread(conversation) = request(
        &desk.gateway,
        Command::StartAgentConversation {
            project: desk.project,
            agent: desk.agent.clone(),
            title: nonce(),
        },
    )
    .await
    else {
        panic!("agent conversation refused");
    };
    let read = desk
        .gateway
        .ticket_desk()
        .read(conversation.id, &desk.agent, &opened.key, None)
        .unwrap();
    assert!(
        read.len() <= a206_runtime::gateway::READ_BUDGET,
        "{}",
        read.len()
    );
    assert!(read.contains(&format!("revision: {}", opened.revision + 64)));
    assert!(read.contains(&opened.brief), "the brief is read whole");
    for criterion in &opened.acceptance {
        // Each criterion is named, with the start of its text.
        assert!(
            read.contains(&criterion.text[..32]),
            "{} is missing",
            criterion.id
        );
    }
    // Older history is paged.
    let Some((_, more)) = read.split_once("history_before ") else {
        panic!("no pointer to older history");
    };
    let before: u64 = more
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap();
    let older = desk
        .gateway
        .ticket_desk()
        .read(conversation.id, &desk.agent, &opened.key, Some(before))
        .unwrap();
    assert!(older.contains(&format!("- #{} ", before - 1)), "{older}");
    // A line cut short is read whole on its own.
    let first = &opened.acceptance[0];
    assert!(read.contains(&format!("ticket_get criterion {}]", first.id)));
    let whole = desk
        .gateway
        .ticket_desk()
        .read_part(
            conversation.id,
            &desk.agent,
            &opened.key,
            a206_runtime::gateway::DeskPart::Criterion(first.id),
        )
        .unwrap();
    assert!(whole.contains(&first.text));
    assert!(whole.contains(&"e".repeat(tickets::MAX_EVIDENCE)));
    let entry = desk
        .gateway
        .ticket_desk()
        .read_part(
            conversation.id,
            &desk.agent,
            &opened.key,
            a206_runtime::gateway::DeskPart::Entry(before),
        )
        .unwrap();
    assert!(
        entry.contains(&"e".repeat(tickets::MAX_EVIDENCE)),
        "{entry}"
    );
    // Another agent's conversation reads nothing through this one.
    let refused = desk
        .gateway
        .ticket_desk()
        .read(conversation.id, &nonce(), &opened.key, None);
    assert!(refused.is_err());
}

#[tokio::test]
async fn an_unclosed_key_in_one_part_hides_no_other_part() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let key_start = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC";
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    let (brief, criterion) = (nonce(), nonce());
    draft.brief = format!("{brief}\npasted by mistake:\n{key_start}");
    draft.acceptance = vec![format!("{criterion} {key_start}"), nonce()];
    draft.backlog = true;
    let opened = desk.ticket(draft).await.ticket;
    let Reply::Thread(conversation) = request(
        &desk.gateway,
        Command::StartAgentConversation {
            project: desk.project,
            agent: desk.agent.clone(),
            title: nonce(),
        },
    )
    .await
    else {
        panic!("agent conversation refused");
    };
    let read = desk
        .gateway
        .ticket_desk()
        .read(conversation.id, &desk.agent, &opened.key, None)
        .unwrap();
    // The run scans the whole result once more before the model sees it.
    let seen = a206_leak_scan::redact(&read).map_or(read.clone(), |r| r.text);
    assert!(!seen.contains("MIIEvQ"), "{seen}");
    assert!(seen.contains(&brief), "{seen}");
    assert!(seen.contains(&criterion), "{seen}");
    // The parts after the key are still read.
    assert!(seen.contains(&opened.acceptance[1].text), "{seen}");
    assert!(seen.contains("## History, newest first"), "{seen}");
}

/// A run that moved its own ticket goes on until it returns, but stops
/// when the ticket is then moved from elsewhere.
#[tokio::test]
async fn a_run_that_moved_its_ticket_stops_when_it_is_moved_again() {
    moved_by_its_run_then_cancelled("outside").await;
}

/// Waiting on the user hands the ticket to the user; the run that did so
/// still stops when the user then cancels it.
#[tokio::test]
async fn a_run_that_handed_its_ticket_to_the_user_stops_when_it_is_cancelled() {
    moved_by_its_run_then_cancelled("user").await;
}

async fn moved_by_its_run_then_cancelled(on: &str) {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let ticket = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await
        .ticket;
    let mut started = desk.work().await;
    let run = started.remove(0);
    let opened = next_request(&mut requests).await;
    let wait = Call::new(
        "ticket_wait",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "on": on,
            "reason": nonce(),
        }),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&wait), ""))
        .await;
    // The run goes on after its own move.
    let held = next_request(&mut requests).await;
    let waited = result_for(api, &held.body, &wait.id).unwrap();
    assert!(waited.contains("\"status\":\"waiting\""), "{waited}");

    desk.status(ticket.id, StatusChange::Cancel { reason: nonce() })
        .await;
    ended(run).await;
    drop(held);
    let Reply::Snapshot(snapshot) = request(&desk.gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let conversation = desk.get(ticket.id).await.ticket.conversations[&desk.agent];
    let worked = snapshot
        .threads
        .iter()
        .find(|t| t.id == conversation)
        .unwrap();
    assert_eq!(worked.state, RunState::Cancelled);
}

/// What the ticket tools return stays within a read's budget and pages on
/// from what it showed, even when cleaning makes text longer (TKT-060).
#[tokio::test]
async fn cleaned_text_still_pages_within_a_read() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    // Each `a://b:c@` names a password the cleaning replaces with a longer
    // mark.
    let grows = |max: usize| "a://b:c@ ".repeat(max / 9);
    let mut opened = vec![];
    for _ in 0..tickets::MAX_PAGE {
        let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
        draft.title = grows(tickets::MAX_TITLE);
        draft.brief = grows(tickets::MAX_BRIEF);
        draft.backlog = true;
        opened.push(desk.ticket(draft).await.ticket);
    }
    let Reply::Thread(conversation) = request(
        &desk.gateway,
        Command::StartAgentConversation {
            project: desk.project,
            agent: desk.agent.clone(),
            title: nonce(),
        },
    )
    .await
    else {
        panic!("agent conversation refused");
    };
    let tools = desk.gateway.ticket_desk();
    let budget = a206_runtime::gateway::READ_BUDGET;

    // A page of tickets ends at the last row it shows.
    let query = a206_runtime::gateway::DeskQuery {
        limit: tickets::MAX_PAGE,
        ..Default::default()
    };
    let list = tools.list(conversation.id, &desk.agent, query).unwrap();
    assert!(list.len() <= budget, "{}", list.len());
    let (_, more) = list.split_once("before ").expect("no next page");
    let next: u64 = more
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .split('.')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let last = list.lines().last().unwrap();
    let shown = opened
        .iter()
        .find(|t| t.key.ends_with(&format!("-{next}")))
        .unwrap();
    assert!(last.starts_with(&format!("{} ", shown.key)), "{last}");

    // A brief cleaned past its share is read on from where it was cut, and
    // history still shows.
    let ticket = &opened[0];
    let read = tools
        .read(conversation.id, &desk.agent, &ticket.key, None)
        .unwrap();
    assert!(read.len() <= budget, "{}", read.len());
    assert!(read.contains("## History, newest first\n- #"), "{read}");
    let (_, rest) = read.split_once("brief_from ").expect("brief not cut");
    let from: usize = rest.split(']').next().unwrap().parse().unwrap();
    let part = tools
        .read_part(
            conversation.id,
            &desk.agent,
            &ticket.key,
            a206_runtime::gateway::DeskPart::Brief(from),
        )
        .unwrap();
    assert!(part.len() <= budget, "{}", part.len());
    assert!(part.contains(&format!("brief from {from}:")), "{part}");
    assert!(!part.contains("c@"), "a password reached the read: {part}");

    // A search matches only what the model may read.
    let query = a206_runtime::gateway::DeskQuery {
        text: Some("b:c@".to_owned()),
        limit: 1,
        ..Default::default()
    };
    let found = tools.list(conversation.id, &desk.agent, query).unwrap();
    assert!(found.contains("No tickets match."), "{found}");
    // What the model can read is found, a page at a time.
    let query = a206_runtime::gateway::DeskQuery {
        text: Some("A://B:".to_owned()),
        limit: 2,
        ..Default::default()
    };
    let found = tools.list(conversation.id, &desk.agent, query).unwrap();
    assert_eq!(found.lines().count(), 3, "{found}");
    assert!(
        found.starts_with("More tickets: call ticket_list with before "),
        "{found}"
    );

    // A field named as it is does not stop criteria being added.
    let before = desk.get(ticket.id).await.ticket;
    let criterion = nonce();
    let edited = tools
        .edit(
            conversation.id,
            &desk.agent,
            &ticket.key,
            before.revision,
            a206_runtime::gateway::DeskEdit {
                // Padded, as the writer trims it.
                title: Some(format!(" {} ", before.title)),
                ..Default::default()
            },
            vec![criterion.clone()],
        )
        .await
        .unwrap();
    assert!(edited.ticket.acceptance.iter().any(|c| c.text == criterion));
    assert_eq!(edited.ticket.title, before.title);
    // ...but is still checked: padded past the limit, it is refused, and
    // nothing changes.
    let refused = tools
        .edit(
            conversation.id,
            &desk.agent,
            &ticket.key,
            edited.ticket.revision,
            a206_runtime::gateway::DeskEdit {
                title: Some(format!(
                    "{}{}",
                    " ".repeat(tickets::MAX_TITLE),
                    before.title
                )),
                ..Default::default()
            },
            vec![nonce()],
        )
        .await;
    assert!(refused.is_err(), "{refused:?}");
    let after = desk.get(ticket.id).await.ticket;
    assert_eq!(after.revision, edited.ticket.revision);
    assert_eq!(after.acceptance.len(), edited.ticket.acceptance.len());

    // A key past any stored number is no ticket, not a failure.
    let key = format!("{}-{}", ticket.key.split('-').next().unwrap(), u64::MAX);
    let missing = tools.read(conversation.id, &desk.agent, &key, None);
    assert!(
        matches!(
            missing,
            Err(a206_runtime::gateway::GatewayError::NotFound(_))
        ),
        "{missing:?}"
    );
}

/// A search looks through a bounded number of tickets per call, and says
/// so when it stops short rather than that nothing matches.
#[tokio::test]
async fn a_search_that_stops_short_says_where_it_goes_on() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let wanted = nonce();
    let mut oldest = desk.draft(TicketKind::Task, TicketPriority::Normal);
    oldest.title = format!("{wanted} {}", oldest.title);
    oldest.backlog = true;
    let oldest = desk.ticket(oldest).await.ticket;
    for _ in 0..4 * tickets::MAX_PAGE {
        let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
        draft.backlog = true;
        desk.ticket(draft).await;
    }
    let Reply::Thread(conversation) = request(
        &desk.gateway,
        Command::StartAgentConversation {
            project: desk.project,
            agent: desk.agent.clone(),
            title: nonce(),
        },
    )
    .await
    else {
        panic!("agent conversation refused");
    };
    let tools = desk.gateway.ticket_desk();
    let search = |before| a206_runtime::gateway::DeskQuery {
        text: Some(wanted.clone()),
        before,
        limit: 10,
        ..Default::default()
    };
    let first = tools
        .list(conversation.id, &desk.agent, search(None))
        .unwrap();
    assert!(!first.contains("No tickets match."), "{first}");
    assert!(first.contains("looked at so far"), "{first}");
    let (_, more) = first.split_once("before ").expect("no way on");
    let before: u64 = more.split('.').next().unwrap().parse().unwrap();
    let next = tools
        .list(conversation.id, &desk.agent, search(Some(before)))
        .unwrap();
    assert!(next.contains(&format!("{} ", oldest.key)), "{next}");
    assert!(!next.contains("More tickets"), "{next}");
    // Found as the very last ticket, filling the page: nothing is left.
    let mut last = search(Some(before));
    last.limit = 1;
    let last = tools.list(conversation.id, &desk.agent, last).unwrap();
    assert!(last.contains(&format!("{} ", oldest.key)), "{last}");
    assert!(!last.contains("More tickets"), "{last}");
}

/// Only the ticket's own run stops: once it ended, a later run in the same
/// conversation goes on when the ticket moves.
#[tokio::test]
async fn a_later_run_in_the_conversation_is_not_stopped() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let ticket = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await
        .ticket;
    let mut started = desk.work().await;
    let run = started.remove(0);
    let opened = next_request(&mut requests).await;
    let wait = Call::new(
        "ticket_wait",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "on": "outside",
            "reason": nonce(),
        }),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&wait), ""))
        .await;
    let opened = next_request(&mut requests).await;
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;

    let conversation = desk.get(ticket.id).await.ticket.conversations[&desk.agent];
    let later = send(&desk.gateway, conversation);
    let held = next_request(&mut requests).await;
    desk.status(ticket.id, StatusChange::Cancel { reason: nonce() })
        .await;
    held.respond(text_response(api, &nonce())).await;
    let thread = finished(later).await;
    assert_ne!(thread.state, RunState::Cancelled);
}

impl Desk {
    /// Another agent staffed on the project, routing work to `routes`, on
    /// `model` if given, with room for `tool_calls` calls a run.
    async fn add_agent(
        &self,
        routes: Vec<String>,
        model: Option<ModelKey>,
        tool_calls: u32,
    ) -> String {
        self.add_reviewed_agent(routes, vec![], model, tool_calls)
            .await
    }

    /// [`Desk::add_agent`], with `reviewers`.
    async fn add_reviewed_agent(
        &self,
        routes: Vec<String>,
        reviewers: Vec<String>,
        model: Option<ModelKey>,
        tool_calls: u32,
    ) -> String {
        self.add_agent_as(routes, reviewers, model, tool_calls, Function::Code)
            .await
    }

    /// [`Desk::add_reviewed_agent`], with `function`.
    /// Disable `agent`: it keeps its staffing but starts nothing (AGT-007).
    async fn disable(&self, agent: &str) {
        let Reply::Agent(found) = request(&self.gateway, Command::Agent { id: agent.into() }).await
        else {
            panic!("agent unavailable");
        };
        let mut draft = found.definition.clone();
        draft.disabled = true;
        let saved = request(
            &self.gateway,
            Command::SaveAgent {
                draft,
                expected_digest: Some(found.digest.clone()),
            },
        )
        .await;
        assert_eq!(saved, Reply::Ok);
    }

    async fn add_agent_as(
        &self,
        routes: Vec<String>,
        reviewers: Vec<String>,
        model: Option<ModelKey>,
        tool_calls: u32,
        function: Function,
    ) -> String {
        self.add_agent_with(routes, reviewers, model, vec![], tool_calls, function)
            .await
    }

    /// [`Desk::add_agent_as`], with `helper_models`.
    async fn add_agent_with(
        &self,
        routes: Vec<String>,
        reviewers: Vec<String>,
        model: Option<ModelKey>,
        helper_models: Vec<ModelKey>,
        tool_calls: u32,
        function: Function,
    ) -> String {
        let agent = format!("a{}", &nonce()[..12]);
        let draft = AgentDraft {
            id: agent.clone(),
            name: nonce(),
            role: nonce(),
            personality: None,
            function,
            instructions: String::new(),
            model: model.map(|key| AgentModel {
                model: key.model,
                connection: None,
            }),
            helper_models: helper_models
                .into_iter()
                .map(|key| AgentModel {
                    model: key.model,
                    connection: None,
                })
                .collect(),
            capabilities: None,
            everywhere: Default::default(),
            tool_permissions: Default::default(),
            routes,
            reviewers,
            skills: vec![],
            max_active: 1,
            effort: None,
            accepts_from: vec![],
            avatar: None,
            disabled: false,
        };
        let saved = request(
            &self.gateway,
            Command::SaveAgent {
                draft,
                expected_digest: None,
            },
        )
        .await;
        assert_eq!(saved, Reply::Ok);
        let mut record = staffing(&agent, self.project);
        record.budget.tool_calls = tool_calls;
        let staffed = request(
            &self.gateway,
            Command::SetStaffing {
                staffing: record,
                expected: None,
            },
        )
        .await;
        assert_eq!(staffed, Reply::Ok);
        agent
    }

    /// A conversation of `agent` in the project.
    async fn conversation(&self, agent: &str) -> Id {
        let Reply::Thread(conversation) = request(
            &self.gateway,
            Command::StartAgentConversation {
                project: self.project,
                agent: agent.to_owned(),
                title: nonce(),
            },
        )
        .await
        else {
            panic!("agent conversation refused");
        };
        conversation.id
    }

    /// Hand `ticket` from `from`, in `conversation`, to `to`.
    async fn hand_off(
        &self,
        conversation: Id,
        from: &str,
        ticket: Id,
        to: &str,
        note: &str,
    ) -> Result<TicketView, a206_runtime::gateway::GatewayError> {
        let revision = self.get(ticket).await.ticket.revision;
        self.gateway
            .ticket_desk()
            .change(
                conversation,
                from,
                &ticket.to_string(),
                Some(revision),
                vec![TicketChange::HandOff {
                    to: Party::Agent(to.to_owned()),
                    note: note.to_owned(),
                }],
                None,
            )
            .await
    }
}

/// An agent opens tickets for, and hands its tickets to, only the agents
/// it routes work to (AGT-050), and is told what would allow the rest
/// (AGT-052); the new owner starts the ticket with the note (TKT-050).
#[tokio::test]
async fn an_agent_passes_work_only_along_its_routes() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model.clone()), 2).await;
    let lead = desk
        .add_agent(vec![desk.agent.clone()], Some(model), 8)
        .await;
    let other = desk.add_agent(vec![], None, 8).await;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.owner = Party::Agent(lead.clone());
    let ticket = desk.ticket(draft).await.ticket;
    let mut started = desk.work().await;
    assert_eq!(started.len(), 1);
    let run = started.remove(0);
    let opened = next_request(&mut requests).await;
    let tools = offered(api, &opened.body);
    for tool in ["ticket_create", "ticket_handoff"] {
        assert!(tools.iter().any(|t| t == tool), "{tool} is not offered");
    }
    let (child_title, note) = (nonce(), nonce());
    let unrouted = Call::new(
        "ticket_create",
        serde_json::json!({"title": nonce(), "owner": other}),
    );
    let child = Call::new(
        "ticket_create",
        serde_json::json!({"title": child_title, "owner": desk.agent, "child": true}),
    );
    let revision = desk.get(ticket.id).await.ticket.revision;
    let astray = Call::new(
        "ticket_handoff",
        serde_json::json!({"ticket": ticket.key, "revision": revision, "to": other, "note": nonce()}),
    );
    let handoff = Call::new(
        "ticket_handoff",
        serde_json::json!({"ticket": ticket.key, "revision": revision, "to": desk.agent, "note": note}),
    );
    opened
        .respond(calls_response(
            api,
            &[
                unrouted.clone(),
                child.clone(),
                astray.clone(),
                handoff.clone(),
            ],
            "",
        ))
        .await;
    let next = next_request(&mut requests).await;
    for refused in [&unrouted, &astray] {
        let refused = result_for(api, &next.body, &refused.id).unwrap();
        assert!(refused.contains(&other), "{refused}");
        assert!(refused.contains(&desk.agent), "{refused}");
        assert!(refused.contains("routes"), "{refused}");
    }
    let made = result_for(api, &next.body, &child.id).unwrap();
    assert!(made.contains("\"status\":\"ready\""), "{made}");
    let handed = result_for(api, &next.body, &handoff.id).unwrap();
    assert!(handed.contains("\"status\":\"ready\""), "{handed}");
    assert!(!handed.contains("handed_to_user"), "{handed}");
    next.respond(text_response(api, &nonce())).await;
    ended(run).await;

    let now = desk.get(ticket.id).await.ticket;
    assert_eq!(now.owner, Party::Agent(desk.agent.clone()));
    assert_eq!(now.assignee, Party::Agent(desk.agent.clone()));
    assert_eq!(now.status, TicketStatus::Ready);
    let page = desk
        .gateway
        .ticket_desk()
        .list(
            desk.conversation(&desk.agent).await,
            &desk.agent,
            a206_runtime::gateway::DeskQuery {
                limit: 20,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(page.contains(&child_title), "{page}");
    let created = desk
        .gateway
        .ticket_desk()
        .find_ticket(desk.conversation(&desk.agent).await, &desk.agent, &{
            let line = page.lines().find(|l| l.contains(&child_title)).unwrap();
            line.split_whitespace().next().unwrap().to_owned()
        })
        .unwrap();
    let created = desk.get(created).await.ticket;
    assert_eq!(created.parent, Some(ticket.id));
    assert_eq!(created.requester, tickets::Requester::Agent(lead.clone()));
    assert_eq!(created.owner, Party::Agent(desk.agent.clone()));

    // The new owner starts the ticket handed to it with the note, though
    // later history fills the brief's room for it.
    desk.comment(ticket.id, &"c".repeat(tickets::MAX_COMMENT))
        .await;
    let started = desk.work().await;
    assert_eq!(started.len(), 2);
    let mut briefs = vec![];
    for _ in 0..2 {
        briefs.push(next_request(&mut requests).await);
    }
    assert!(
        briefs.iter().any(|b| b.body.to_string().contains(&note)),
        "no brief carries the note"
    );
}

/// A manager moves a Ready ticket among its team, along its routes, but
/// never one a run works; an agent of any other function moves only its
/// own (AGT-092).
#[tokio::test]
async fn a_manager_moves_waiting_work_among_its_team() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let peer = desk.add_agent(vec![], None, 8).await;
    let outsider = desk.add_agent(vec![], None, 8).await;
    let reviewer = desk.add_agent(vec![], None, 8).await;
    let team = vec![desk.agent.clone(), peer.clone()];
    let lead = desk
        .add_agent_as(
            team.clone(),
            vec![reviewer.clone()],
            None,
            8,
            Function::Manage,
        )
        .await;
    let coder = desk.add_agent(team, None, 8).await;
    let ticket = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await
        .ticket;
    assert_eq!(ticket.status, TicketStatus::Ready);
    let tools = desk.gateway.ticket_desk();
    let hand = |to: &str| {
        vec![TicketChange::HandOff {
            to: Party::Agent(to.to_owned()),
            note: nonce(),
        }]
    };
    let at = ticket.revision;
    let by_coder = desk.conversation(&coder).await;
    let refused = tools
        .change(by_coder, &coder, &ticket.key, Some(at), hand(&peer), None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("manager"), "{refused}");
    let by_lead = desk.conversation(&lead).await;
    let astray = tools
        .change(by_lead, &lead, &ticket.key, Some(at), hand(&outsider), None)
        .await
        .unwrap_err();
    assert!(astray.to_string().contains("routes"), "{astray}");
    // Its reviewers take its own work, never its team's.
    let outside = tools
        .change(by_lead, &lead, &ticket.key, Some(at), hand(&reviewer), None)
        .await
        .unwrap_err();
    assert!(outside.to_string().contains(&reviewer), "{outside}");
    let moved = tools
        .change(by_lead, &lead, &ticket.key, Some(at), hand(&peer), None)
        .await
        .unwrap()
        .ticket;
    assert_eq!(moved.owner, Party::Agent(peer.clone()));
    assert_eq!(moved.assignee, Party::Agent(peer.clone()));
    assert_eq!(moved.status, TicketStatus::Ready);
    // Its team member's ticket, once a run works it, stays where it is.
    let mut started = desk.work().await;
    assert_eq!(started.len(), 1);
    let active = desk.get(ticket.id).await.ticket;
    assert_eq!(active.status, TicketStatus::Active);
    assert!(
        tools
            .change(
                by_lead,
                &lead,
                &ticket.key,
                Some(active.revision),
                hand(&desk.agent),
                None,
            )
            .await
            .is_err()
    );
    drop(started.remove(0));
}

/// Work passed back and forth goes to the user after 16 handoffs without
/// them (TKT-053); once the user takes part, it is passed on again.
#[tokio::test]
async fn work_passed_in_a_loop_goes_to_the_user() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let lead = desk.add_agent(vec![desk.agent.clone()], None, 8).await;
    let (at_lead, at_worker) = (
        desk.conversation(&lead).await,
        desk.conversation(&desk.agent).await,
    );
    // Opened by the lead for itself: the worker may hand it back to its
    // requester though it routes work nowhere.
    let opened = desk
        .gateway
        .ticket_desk()
        .create(
            at_lead,
            &lead,
            None,
            a206_runtime::gateway::DeskTicket {
                title: nonce(),
                brief: nonce(),
                acceptance: vec![],
                priority: TicketPriority::Normal,
                owner: Party::Agent(lead.clone()),
                child: false,
                links: vec![],
            },
        )
        .unwrap()
        .ticket;
    let mut notes = vec![];
    for n in 0..tickets::MAX_HANDOFFS {
        // The latest is as long as a note may be.
        let note = if n + 1 == tickets::MAX_HANDOFFS {
            format!("{}{}", nonce(), "n".repeat(tickets::MAX_REASON - 32))
        } else {
            nonce()
        };
        let view = if n % 2 == 0 {
            desk.hand_off(at_lead, &lead, opened.id, &desk.agent, &note)
                .await
        } else {
            desk.hand_off(at_worker, &desk.agent, opened.id, &lead, &note)
                .await
        };
        assert_eq!(view.unwrap().ticket.status, TicketStatus::Ready);
        notes.push(note);
    }
    // Sixteen handoffs ended with the lead; the seventeenth goes to the
    // user, with the handoffs before it.
    let stopped = desk
        .hand_off(at_lead, &lead, opened.id, &desk.agent, &nonce())
        .await
        .unwrap()
        .ticket;
    assert_eq!(stopped.status, TicketStatus::Waiting);
    assert_eq!(stopped.waiting, Some(WaitingOn::User));
    assert_eq!(stopped.assignee, Party::User);
    assert_eq!(stopped.owner, Party::Agent(lead.clone()));
    let asked = desk
        .get(opened.id)
        .await
        .recent
        .iter()
        .find_map(|e| match &e.event {
            TicketEvent::Held {
                to: Party::User,
                note: Some(note),
                ..
            } => Some(note.clone()),
            _ => None,
        })
        .unwrap();
    assert!(asked.contains("16 times"), "{asked}");
    // Every handoff is listed, the long one cut short.
    assert_eq!(
        asked.matches("\n- ").count(),
        tickets::MAX_HANDOFFS,
        "{asked}"
    );
    assert!(asked.len() <= tickets::MAX_REASON, "{}", asked.len());
    assert!(asked.contains(&notes[0]), "{asked}");
    assert!(asked.contains(&notes.last().unwrap()[..32]), "{asked}");

    // The user answers by giving it back to its owner; it may be handed
    // on again.
    let revision = stopped.revision;
    let reply = request(
        &desk.gateway,
        Command::ChangeTicket {
            id: opened.id,
            expected_revision: Some(revision),
            change: TicketChange::Status(StatusChange::Ready),
        },
    )
    .await;
    assert!(matches!(reply, Reply::Ticket(_)), "{reply:?}");
    let view = desk
        .hand_off(at_lead, &lead, opened.id, &desk.agent, &nonce())
        .await
        .unwrap();
    assert_eq!(view.ticket.owner, Party::Agent(desk.agent.clone()));
}

/// An agent has at most 64 open tickets it opened, and a run opens at
/// most 32 (TKT-061); a refusal says why.
#[tokio::test]
async fn a_helper_reports_to_its_agent_and_opens_no_tickets() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let agent = desk
        .add_agent_with(
            vec![],
            vec![],
            Some(model.clone()),
            vec![model.clone()],
            8,
            Function::Code,
        )
        .await;
    let conversation = desk.conversation(&agent).await;
    let Reply::Thread(helper) = request(
        &desk.gateway,
        Command::CreateSubagent {
            parent: conversation,
            title: nonce(),
            mode: Mode::Code,
            model,
            requested: BTreeSet::new(),
        },
    )
    .await
    else {
        panic!("helper refused");
    };
    let draft = || a206_runtime::gateway::DeskTicket {
        title: nonce(),
        brief: String::new(),
        acceptance: vec![],
        priority: TicketPriority::Low,
        owner: Party::User,
        child: false,
        links: vec![],
    };
    let tickets_desk = desk.gateway.ticket_desk();
    let refused = tickets_desk
        .create(helper.id, &agent, None, draft())
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("a helper cannot open tickets"),
        "{refused}"
    );
    // Nor by a trigger later; a message to its agent is fine.
    let triggers = desk.gateway.trigger_desk();
    let hourly = || a206_core::triggers::TriggerSource::Clock {
        schedule: a206_core::schedule::Schedule::Every {
            seconds: 3600,
            anchor: None,
        },
    };
    let ticket_trigger = triggers
        .add(
            helper.id,
            &agent,
            nonce(),
            hourly(),
            a206_runtime::gateway::AgentAction::Ticket {
                title: nonce(),
                brief: String::new(),
                priority: TicketPriority::Low,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        ticket_trigger.contains("a helper cannot open tickets"),
        "{ticket_trigger}"
    );
    triggers
        .add(
            helper.id,
            &agent,
            nonce(),
            hourly(),
            a206_runtime::gateway::AgentAction::Message(nonce()),
        )
        .unwrap();
    // It still reads its project's tickets.
    tickets_desk
        .list(helper.id, &agent, Default::default())
        .unwrap();
    // A permission set under a tool's old name is set under its new one.
    let set = request(
        &desk.gateway,
        Command::SetToolPermission {
            thread: helper.id,
            tool: "subagent_spawn".into(),
            permission: Some(ToolPermission::Ask),
        },
    )
    .await;
    assert_eq!(set, Reply::Ok);
    let stored = desk
        .gateway
        .snapshot()
        .unwrap()
        .threads
        .into_iter()
        .find(|t| t.id == helper.id)
        .unwrap()
        .tool_permissions;
    assert_eq!(stored.get("helper_spawn"), Some(&ToolPermission::Ask));
    assert!(!stored.contains_key("subagent_spawn"), "{stored:?}");
    // So is one on staffing: a client from before the rename means its old
    // name, whatever new name it passed back unread.
    let staffed = || {
        desk.gateway
            .snapshot()
            .unwrap()
            .staffing
            .into_iter()
            .find(|s| s.agent == agent)
            .unwrap()
    };
    let before = staffed();
    let mut sent = before.clone();
    sent.tool_permissions
        .insert("helper_spawn".into(), ToolPermission::Allow);
    sent.tool_permissions
        .insert("subagent_spawn".into(), ToolPermission::Deny);
    let set = request(
        &desk.gateway,
        Command::SetStaffing {
            staffing: sent,
            expected: Some(before),
        },
    )
    .await;
    assert_eq!(set, Reply::Ok);
    let after = staffed().tool_permissions;
    assert_eq!(after.get("helper_spawn"), Some(&ToolPermission::Deny));
    assert!(!after.contains_key("subagent_spawn"), "{after:?}");
    // Its agent can open tickets, and the helper is not offered the tool
    // (RUN-055).
    tickets_desk
        .create(conversation, &agent, None, draft())
        .unwrap();
    let host = a206_runtime::ticket_tool::TicketHost::new(tickets_desk);
    let offered = |thread| {
        let scope = a206_runtime::tools::ToolScope {
            thread,
            workspace: None,
            capabilities: BTreeSet::new(),
            programs: vec![],
            folders: vec![],
            folder_expiries: vec![],
            agent: Some(agent.clone()),
            ticket: None,
        };
        let host = &host;
        async move {
            a206_runtime::tools::ToolHost::list(host, &scope)
                .await
                .tools
                .into_iter()
                .map(|spec| spec.name)
                .collect::<Vec<_>>()
        }
    };
    let own = offered(conversation).await;
    assert!(own.iter().any(|name| name == "ticket_create"), "{own:?}");
    let helpers = offered(helper.id).await;
    assert!(
        !helpers.iter().any(|name| name == "ticket_create"),
        "{helpers:?}"
    );
    assert!(
        helpers.iter().any(|name| name == "ticket_comment"),
        "{helpers:?}"
    );
}

#[tokio::test]
async fn a_helper_works_as_its_agent_or_an_agent_of_its_routes() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let planner = desk
        .add_agent_as(vec![], vec![], None, 8, Function::Plan)
        .await;
    // A coder whose own capabilities stop short of its function's.
    let reader = desk
        .add_agent_as(vec![], vec![], None, 8, Function::Code)
        .await;
    let Reply::Agent(found) = request(&desk.gateway, Command::Agent { id: reader.clone() }).await
    else {
        panic!("no agent");
    };
    let mut draft = found.definition.clone();
    draft.capabilities = Some([Capability::ReadWorkspace].into());
    let saved = request(
        &desk.gateway,
        Command::SaveAgent {
            draft,
            expected_digest: Some(found.digest.clone()),
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    let agent = desk
        .add_agent_with(
            vec![planner.clone(), reader.clone()],
            vec![],
            Some(model.clone()),
            vec![model.clone()],
            8,
            Function::Code,
        )
        .await;
    // Staffed to read and write the workspace.
    let before = desk
        .gateway
        .snapshot()
        .unwrap()
        .staffing
        .into_iter()
        .find(|s| s.agent == agent)
        .unwrap();
    let mut staffed = before.clone();
    staffed.capabilities = [Capability::ReadWorkspace, Capability::WriteWorkspace].into();
    let set = request(
        &desk.gateway,
        Command::SetStaffing {
            staffing: staffed,
            expected: Some(before),
        },
    )
    .await;
    assert_eq!(set, Reply::Ok);
    let conversation = desk.conversation(&agent).await;
    let both: BTreeSet<_> = [Capability::ReadWorkspace, Capability::WriteWorkspace].into();
    let helper = |parent, borrow: Option<String>, model: ModelKey| {
        request(
            &desk.gateway,
            Command::CreateHelper {
                parent,
                title: nonce(),
                model,
                requested: both.clone(),
                borrow,
            },
        )
    };

    // As its own agent, in its function's mode, with what it asked for.
    let Reply::Thread(own) = helper(conversation, None, model.clone()).await else {
        panic!("helper refused");
    };
    assert_eq!(
        own.works_as.as_ref().map(|a| a.id.as_str()),
        Some(agent.as_str())
    );
    assert_eq!(own.parent, Some(conversation));
    assert_eq!(own.mode, Mode::Code);
    assert_eq!(own.grant.capabilities, both);
    assert!(own.agent.is_none());
    // It keeps that agent's mode.
    let Reply::Error(switched) = request(
        &desk.gateway,
        Command::ConfigureThread {
            id: own.id,
            mode: Mode::Plan,
            model: own.model.clone(),
            subagent_models: BTreeSet::new(),
        },
    )
    .await
    else {
        panic!("a helper's mode changed");
    };
    assert_eq!(switched.kind, ErrorKind::PermissionDenied);

    // Borrowing a routed agent: its function, narrowed to its ceiling.
    let Reply::Thread(borrowed) = helper(conversation, Some(planner.clone()), model.clone()).await
    else {
        panic!("borrowing refused");
    };
    assert_eq!(
        borrowed.works_as.as_ref().map(|a| a.id.as_str()),
        Some(planner.as_str())
    );
    assert_eq!(borrowed.mode, Mode::Plan);
    assert!(
        !borrowed
            .grant
            .capabilities
            .contains(&Capability::WriteWorkspace),
        "{:?}",
        borrowed.grant.capabilities
    );
    assert!(borrowed.grant.capabilities.is_subset(&both));
    // And to its own capabilities, short of its function's.
    let Reply::Thread(reading) = helper(conversation, Some(reader.clone()), model.clone()).await
    else {
        panic!("borrowing refused");
    };
    assert_eq!(reading.mode, Mode::Code);
    assert_eq!(
        reading.grant.capabilities,
        [Capability::ReadWorkspace].into()
    );

    // Not an agent of its routes, a model that is not a helper model, or
    // a conversation of no agent: refused.
    let Reply::Error(unrouted) =
        helper(conversation, Some(desk.agent.clone()), model.clone()).await
    else {
        panic!("an unrouted agent was borrowed");
    };
    assert_eq!(unrouted.kind, ErrorKind::PermissionDenied);
    let other = ModelKey {
        provider: model.provider,
        model: nonce(),
    };
    assert!(matches!(
        helper(conversation, None, other).await,
        Reply::Error(_)
    ));
    let Reply::Thread(plain) = request(
        &desk.gateway,
        Command::CreateThread {
            title: nonce(),
            mode: Mode::Code,
        },
    )
    .await
    else {
        panic!("conversation refused");
    };
    let allowed = request(
        &desk.gateway,
        Command::SetSubagentModel {
            id: plain.id,
            model: model.clone(),
            allowed: true,
        },
    )
    .await;
    assert!(!matches!(allowed, Reply::Error(_)), "{allowed:?}");
    let Reply::Error(no_agent) = helper(plain.id, None, model).await else {
        panic!("a helper as no agent");
    };
    assert_eq!(no_agent.kind, ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn an_agent_without_helper_models_lends_its_own_model_until_removed() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    // A chat agent naming no helper models (RUN-058).
    let agent = desk
        .add_agent_with(
            vec![],
            vec![],
            Some(model.clone()),
            vec![],
            8,
            Function::Chat,
        )
        .await;
    let conversation = desk.conversation(&agent).await;
    let helper = || {
        request(
            &desk.gateway,
            Command::CreateHelper {
                parent: conversation,
                title: nonce(),
                model: model.clone(),
                requested: BTreeSet::new(),
                borrow: None,
            },
        )
    };
    let started = helper().await;
    assert!(matches!(started, Reply::Thread(_)), "{started:?}");
    let stored = |desk: &Desk| {
        desk.gateway
            .snapshot()
            .unwrap()
            .threads
            .into_iter()
            .find(|t| t.id == conversation)
            .unwrap()
    };
    // Stored on the conversation, so clients show it as permitted.
    let thread = stored(&desk);
    assert_eq!(thread.subagent_models, [model.clone()].into());
    assert!(thread.helper_models_set);
    let set = |allowed| {
        request(
            &desk.gateway,
            Command::SetSubagentModel {
                id: conversation,
                model: model.clone(),
                allowed,
            },
        )
    };
    // The user removes it: helpers on it are refused.
    assert!(!matches!(set(false).await, Reply::Error(_)));
    let Reply::Error(withheld) = helper().await else {
        panic!("a removed model started a helper");
    };
    assert_eq!(withheld.kind, ErrorKind::PermissionDenied);

    // Permitted again, then turned off on the agent: none starts.
    assert!(!matches!(set(true).await, Reply::Error(_)));
    assert!(matches!(helper().await, Reply::Thread(_)));
    let Reply::Agent(found) = request(&desk.gateway, Command::Agent { id: agent.clone() }).await
    else {
        panic!("no agent");
    };
    let mut draft = found.definition.clone();
    let mut own = Function::Chat.ceiling();
    own.remove(&Capability::SpawnAgent);
    draft.capabilities = Some(own);
    draft.helper_models = vec![];
    let saved = request(
        &desk.gateway,
        Command::SaveAgent {
            draft,
            expected_digest: Some(found.digest),
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    assert!(
        !stored(&desk)
            .grant
            .capabilities
            .contains(&Capability::SpawnAgent)
    );
    assert!(matches!(helper().await, Reply::Error(_)));
}

#[tokio::test]
async fn an_agent_without_a_model_waits_for_one_and_the_users_choice_sticks() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    // No model chosen yet: no default is fixed until it has one (RUN-058).
    let agent = desk
        .add_agent_with(vec![], vec![], None, vec![], 8, Function::Chat)
        .await;
    let conversation = desk.conversation(&agent).await;
    let stored = || {
        desk.gateway
            .snapshot()
            .unwrap()
            .threads
            .into_iter()
            .find(|t| t.id == conversation)
            .unwrap()
    };
    let thread = stored();
    assert!(thread.subagent_models.is_empty() && !thread.helper_models_set);
    // The user permits and then removes a helper model: their choice is
    // kept, so no later run puts a default back.
    for allowed in [true, false] {
        let reply = request(
            &desk.gateway,
            Command::SetSubagentModel {
                id: conversation,
                model: model.clone(),
                allowed,
            },
        )
        .await;
        assert!(!matches!(reply, Reply::Error(_)), "{reply:?}");
    }
    let thread = stored();
    assert!(thread.subagent_models.is_empty() && thread.helper_models_set);
}

#[tokio::test]
async fn an_agent_opens_a_bounded_number_of_tickets() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    // Room in its run for more calls than it may open tickets.
    let runner = desk.add_agent(vec![], Some(model), 64).await;
    let draft = || a206_runtime::gateway::DeskTicket {
        title: nonce(),
        brief: String::new(),
        acceptance: vec![],
        priority: TicketPriority::Low,
        owner: Party::User,
        child: false,
        links: vec![],
    };
    let at = desk.conversation(&desk.agent).await;
    let tickets_desk = desk.gateway.ticket_desk();
    let mut opened = vec![];
    for _ in 0..tickets::MAX_OPENED_BY_AGENT {
        opened.push(tickets_desk.create(at, &desk.agent, None, draft()).unwrap());
    }
    let refused = tickets_desk
        .create(at, &desk.agent, None, draft())
        .unwrap_err()
        .to_string();
    assert!(refused.contains("64 open tickets"), "{refused}");
    // One closing makes room for one more.
    desk.status(
        opened[0].ticket.id,
        StatusChange::Cancel { reason: nonce() },
    )
    .await;
    tickets_desk.create(at, &desk.agent, None, draft()).unwrap();
    for view in &opened[1..] {
        desk.status(view.ticket.id, StatusChange::Cancel { reason: nonce() })
            .await;
    }

    // A run opens at most 32.
    let mut work = desk.draft(TicketKind::Task, TicketPriority::Normal);
    work.owner = Party::Agent(runner.clone());
    let ticket = desk.ticket(work).await.ticket;
    let mut started = desk.work().await;
    let run = started.remove(0);
    assert_eq!(run.ticket, ticket.id);
    let first = next_request(&mut requests).await;
    let create = || {
        Call::new(
            "ticket_create",
            serde_json::json!({"title": nonce(), "owner": "user"}),
        )
    };
    let calls: Vec<Call> = (0..tickets::MAX_OPENED_PER_RUN).map(|_| create()).collect();
    first.respond(calls_response(api, &calls, "")).await;
    let second = next_request(&mut requests).await;
    for call in &calls {
        let made = result_for(api, &second.body, &call.id).unwrap();
        assert!(made.contains("\"status\":\"ready\""), "{made}");
    }
    let over = create();
    second
        .respond(calls_response(api, std::slice::from_ref(&over), ""))
        .await;
    let third = next_request(&mut requests).await;
    let refused = result_for(api, &third.body, &over.id).unwrap();
    assert!(refused.contains("at most 32"), "{refused}");
    third.respond(text_response(api, &nonce())).await;
    let conversation = run.conversation;
    ended(run).await;
    // Work its run left going, such as a helper, still counts against it.
    let late = tickets_desk
        .create(conversation, &runner, None, draft())
        .unwrap_err()
        .to_string();
    assert!(late.contains("at most 32"), "{late}");

    // An agent with open tickets it opened is not deleted, so a later
    // agent with its ID never becomes their requester.
    desk.status(ticket.id, StatusChange::Cancel { reason: nonce() })
        .await;
    let unstaffed = request(
        &desk.gateway,
        Command::RemoveStaffing {
            expected: {
                let mut record = staffing(&runner, desk.project);
                record.budget.tool_calls = 64;
                record
            },
        },
    )
    .await;
    assert_eq!(unstaffed, Reply::Ok);
    let Reply::Agent(found) = request(&desk.gateway, Command::Agent { id: runner.clone() }).await
    else {
        panic!("no agent");
    };
    let deleted = request(
        &desk.gateway,
        Command::DeleteAgent {
            id: runner.clone(),
            expected_digest: found.digest.clone(),
        },
    )
    .await;
    assert!(
        format!("{deleted:?}").contains("open tickets the agent opened"),
        "{deleted:?}"
    );
}

/// A run the user started in a ticket's conversation that moved the ticket
/// goes on, but stops when the ticket is then moved from elsewhere, as a
/// run the gateway started does.
#[tokio::test]
async fn a_user_started_run_that_moved_its_ticket_stops_when_it_moves_again() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let ticket = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await
        .ticket;
    let run = desk.work().await.remove(0);
    let conversation = run.conversation;
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;
    assert_eq!(
        desk.get(ticket.id).await.ticket.status,
        TicketStatus::Active
    );

    // The user asks in the conversation; that run moves the ticket and
    // goes on.
    let asked = send(&desk.gateway, conversation);
    let opened = next_request(&mut requests).await;
    let wait = Call::new(
        "ticket_wait",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "on": "outside",
            "reason": nonce(),
        }),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&wait), ""))
        .await;
    let held = next_request(&mut requests).await;
    let waited = result_for(api, &held.body, &wait.id).unwrap();
    assert!(waited.contains("\"status\":\"waiting\""), "{waited}");

    desk.status(ticket.id, StatusChange::Cancel { reason: nonce() })
        .await;
    finished(asked).await;
    drop(held);
    let Reply::Snapshot(snapshot) = request(&desk.gateway, Command::Snapshot).await else {
        panic!("no snapshot");
    };
    let worked = snapshot
        .threads
        .iter()
        .find(|t| t.id == conversation)
        .unwrap();
    assert_eq!(worked.state, RunState::Cancelled);
}

/// Sent for review, a ticket goes to its owner's reviewer, who is started
/// on it in its own conversation and approves it or returns it with
/// changes; returned, the owner works it again (TKT-051, TKT-052). A
/// review that ends without a verdict goes to the user.
#[tokio::test]
async fn a_reviewer_returns_or_approves_the_work() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let reviewer = desk.add_agent(vec![], Some(model.clone()), 8).await;
    // Listed first, but disabled: it is passed over, as it could never do
    // the review.
    let manager = desk.add_agent(vec![], None, 8).await;
    desk.disable(&manager).await;
    let owner = desk
        .add_reviewed_agent(
            vec![],
            vec![manager.clone(), reviewer.clone()],
            Some(model),
            8,
        )
        .await;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.owner = Party::Agent(owner.clone());
    let ticket = desk.ticket(draft).await.ticket;
    // A credential pasted into the ticket reaches neither brief.
    let secret = format!("sk-ant-api03-{}{}", nonce(), nonce());
    // Split by a hidden tag character, which is removed before the brief
    // is scanned, so the key is still seen.
    let (head, tail) = secret.split_at(20);
    desk.comment(ticket.id, &format!("the key is {head}\u{E0041}{tail}"))
        .await;
    // And one set apart from the word before it only by a hidden one.
    let beside = format!("sk-ant-api03-{}{}", nonce(), nonce());
    desk.comment(ticket.id, &format!("the key isabc\u{E0041}{beside}"))
        .await;
    let submit = |revision: u64| {
        Call::new(
            "ticket_submit",
            serde_json::json!({"ticket": ticket.key, "revision": revision}),
        )
    };

    // The owner checks its criterion and sends the ticket for review.
    let run = desk.work().await.remove(0);
    let opened = next_request(&mut requests).await;
    assert!(!opened.body.to_string().contains(&secret));
    assert!(!opened.body.to_string().contains(&beside));
    let check = Call::new(
        "ticket_check",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "criterion": ticket.acceptance[0].id,
            "evidence": nonce(),
        }),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&check), ""))
        .await;
    let checked = next_request(&mut requests).await;
    // With a reviewer to send it to, it is not closed on its own say-so.
    let close = Call::new(
        "ticket_close",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "as": "done",
        }),
    );
    checked
        .respond(calls_response(api, std::slice::from_ref(&close), ""))
        .await;
    let checked = next_request(&mut requests).await;
    let refused = result_for(api, &checked.body, &close.id).unwrap();
    assert!(refused.contains("ticket_submit"), "{refused}");
    assert_eq!(
        desk.get(ticket.id).await.ticket.status,
        TicketStatus::Active
    );
    let sent = submit(desk.get(ticket.id).await.ticket.revision);
    checked
        .respond(calls_response(api, std::slice::from_ref(&sent), ""))
        .await;
    let next = next_request(&mut requests).await;
    let answer = result_for(api, &next.body, &sent.id).unwrap();
    assert!(answer.contains("\"status\":\"review\""), "{answer}");
    assert!(answer.contains(&reviewer), "{answer}");
    next.respond(text_response(api, &nonce())).await;
    ended(run).await;

    // The reviewer is started on it and asks for changes.
    let run = desk.work().await.remove(0);
    let review = next_request(&mut requests).await;
    let brief = review.body.to_string();
    assert!(brief.contains("review ticket"), "{brief}");
    assert!(
        !brief.contains(&secret),
        "the credential reached the reviewer"
    );
    assert!(
        !brief.contains(&beside),
        "the credential reached the reviewer"
    );
    assert!(brief.contains(&ticket.key), "{brief}");
    // Started once for each sending.
    assert!(desk.work().await.is_empty());
    let wanted = nonce();
    let changes = Call::new(
        "ticket_review",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "verdict": "request_changes",
            "comment": wanted,
        }),
    );
    review
        .respond(calls_response(api, std::slice::from_ref(&changes), ""))
        .await;
    let next = next_request(&mut requests).await;
    let answer = result_for(api, &next.body, &changes.id).unwrap();
    assert!(answer.contains("\"status\":\"ready\""), "{answer}");
    next.respond(text_response(api, &nonce())).await;
    ended(run).await;
    let returned = desk.get(ticket.id).await.ticket;
    assert_eq!(returned.assignee, Party::Agent(owner.clone()));

    // The owner works it again, told what to change, and sends it again.
    let run = desk.work().await.remove(0);
    let again = next_request(&mut requests).await;
    assert!(
        again.body.to_string().contains(&wanted),
        "the brief lacks the review"
    );
    let resent = submit(desk.get(ticket.id).await.ticket.revision);
    again
        .respond(calls_response(api, std::slice::from_ref(&resent), ""))
        .await;
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;

    // The reviewer approves it: it is Done.
    let run = desk.work().await.remove(0);
    let review = next_request(&mut requests).await;
    let approve = Call::new(
        "ticket_review",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "verdict": "approve",
        }),
    );
    review
        .respond(calls_response(api, std::slice::from_ref(&approve), ""))
        .await;
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;
    assert_eq!(desk.get(ticket.id).await.ticket.status, TicketStatus::Done);

    // The user sends another for review; the reviewer's run ends with no
    // verdict, so the ticket comes to the user.
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.owner = Party::Agent(owner.clone());
    draft.backlog = true;
    let other = desk.ticket(draft).await.ticket;
    desk.status(other.id, StatusChange::Ready).await;
    let revision = desk.get(other.id).await.ticket.revision;
    let reply = request(
        &desk.gateway,
        Command::ChangeTicket {
            id: other.id,
            expected_revision: Some(revision),
            change: TicketChange::Submit,
        },
    )
    .await;
    assert!(matches!(reply, Reply::Ticket(_)), "{reply:?}");
    let run = desk.work().await.remove(0);
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;
    let left = desk.get(other.id).await;
    assert_eq!(left.ticket.status, TicketStatus::Waiting);
    assert_eq!(left.ticket.assignee, Party::User);
    assert!(gateway_comment(&left).contains("without a verdict"));
}

/// An owner with no reviewer staffed sends the work to its requester, or
/// to the user (TKT-051).
#[tokio::test]
async fn without_a_reviewer_the_requester_reviews() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    // Its reviewer is not staffed on the project.
    let owner = desk
        .add_reviewed_agent(vec![], vec![format!("a{}", &nonce()[..12])], None, 8)
        .await;
    let lead = desk.add_agent(vec![owner.clone()], None, 8).await;
    let at_lead = desk.conversation(&lead).await;
    let at_owner = desk.conversation(&owner).await;
    let tickets_desk = desk.gateway.ticket_desk();
    let open = |requested: bool| {
        let tickets_desk = tickets_desk.clone();
        let (owner, lead) = (owner.clone(), lead.clone());
        let desk = &desk;
        async move {
            let draft = a206_runtime::gateway::DeskTicket {
                title: nonce(),
                brief: nonce(),
                acceptance: vec![],
                priority: TicketPriority::Normal,
                owner: Party::Agent(owner.clone()),
                child: false,
                links: vec![],
            };
            if requested {
                tickets_desk
                    .create(at_lead, &lead, None, draft)
                    .unwrap()
                    .ticket
            } else {
                let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
                draft.owner = Party::Agent(owner);
                desk.ticket(draft).await.ticket
            }
        }
    };
    for (requested, reviewer) in [(true, Party::Agent(lead.clone())), (false, Party::User)] {
        let ticket = open(requested).await;
        let view = tickets_desk
            .change(
                at_owner,
                &owner,
                &ticket.key,
                Some(ticket.revision),
                vec![TicketChange::Submit],
                None,
            )
            .await;
        // Only the owner working it sends it, so the user's move stands in.
        assert!(view.is_err());
        let reply = request(
            &desk.gateway,
            Command::ChangeTicket {
                id: ticket.id,
                expected_revision: Some(ticket.revision),
                change: TicketChange::Submit,
            },
        )
        .await;
        let Reply::Ticket(view) = reply else {
            panic!("{reply:?}");
        };
        assert_eq!(view.ticket.status, TicketStatus::Review);
        assert_eq!(view.ticket.assignee, reviewer);
        assert_eq!(view.ticket.owner, Party::Agent(owner.clone()));
    }
}

#[tokio::test]
async fn the_agent_that_asked_for_a_ticket_hears_it_closed() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let lead = desk.add_agent(vec![], Some(model), 8).await;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.owner = Party::Agent(lead.clone());
    let worked = desk.ticket(draft).await.ticket;
    let run = desk.work().await.remove(0);
    let conversation = run.conversation;
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;
    let draft = || a206_runtime::gateway::DeskTicket {
        title: nonce(),
        brief: String::new(),
        acceptance: vec![],
        priority: TicketPriority::Low,
        owner: Party::User,
        child: false,
        links: vec![],
    };
    let tickets_desk = desk.gateway.ticket_desk();
    let asked = tickets_desk
        .create(conversation, &lead, Some(worked.id), draft())
        .unwrap()
        .ticket;
    let dropped = tickets_desk
        .create(conversation, &lead, Some(worked.id), draft())
        .unwrap()
        .ticket;

    // Cancelled by the agent itself: nothing to tell it (AGT-043).
    tickets_desk
        .change(
            conversation,
            &lead,
            &dropped.key,
            Some(desk.get(dropped.id).await.ticket.revision),
            vec![TicketChange::Status(StatusChange::Cancel {
                reason: nonce(),
            })],
            None,
        )
        .await
        .unwrap();
    assert!(desk.deliver().is_empty());

    // Not a manager, it is not told of the work's other moves (AGT-094).
    desk.status(asked.id, StatusChange::Wait(WaitingOn::Outside(nonce())))
        .await;
    assert!(desk.deliver().is_empty());

    // Closed by the user: the agent is woken on the ticket it asked from
    // (TKT-054).
    let reason = nonce();
    desk.status(
        asked.id,
        StatusChange::Cancel {
            reason: reason.clone(),
        },
    )
    .await;
    let mut woken = desk.deliver();
    assert_eq!(woken.len(), 1);
    let run = woken.remove(0);
    assert_eq!(run.conversation, conversation);
    let opened = next_request(&mut requests).await;
    let body = opened.body.to_string();
    let sent = &body[body.rfind("News on ticket").expect("news")..];
    assert!(sent.contains(&worked.key), "{sent}");
    assert!(
        sent.contains(&format!("ticket {}, which you asked for", asked.key)),
        "{sent}"
    );
    assert!(sent.contains(&reason), "{sent}");
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;
    assert!(desk.deliver().is_empty());

    // Closed while the asking ticket waits: no news then, but its next
    // brief says how the ticket it asked for ended.
    let later = tickets_desk
        .create(conversation, &lead, Some(worked.id), draft())
        .unwrap()
        .ticket;
    desk.status(worked.id, StatusChange::Wait(WaitingOn::Outside(nonce())))
        .await;
    let why = nonce();
    desk.status(
        later.id,
        StatusChange::Cancel {
            reason: why.clone(),
        },
    )
    .await;
    assert!(desk.deliver().is_empty());
    desk.status(worked.id, StatusChange::Ready).await;
    let run = desk.work().await.remove(0);
    let opened = next_request(&mut requests).await;
    let body = opened.body.to_string();
    let brief = &body[body.rfind("You are assigned ticket").expect("brief")..];
    assert!(
        brief.contains(&format!("asked for {} ", later.key)),
        "{brief}"
    );
    assert!(brief.contains(&why), "{brief}");
    opened.respond(text_response(api, &nonce())).await;
    ended(run).await;
}

/// A manager hears, on the ticket it works, when work it handed out
/// changes status, whether it opened that work for an agent of its team or
/// handed it one (AGT-094); not of what it did itself, and a close it
/// asked for only once (TKT-054).
#[tokio::test]
async fn a_manager_hears_how_the_work_it_handed_out_moves() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let peer = desk.add_agent(vec![], None, 8).await;
    let lead = desk
        .add_agent_as(
            vec![desk.agent.clone(), peer.clone()],
            vec![],
            Some(model),
            8,
            Function::Manage,
        )
        .await;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.owner = Party::Agent(lead.clone());
    let worked = desk.ticket(draft).await.ticket;
    let run = desk.work().await.remove(0);
    let conversation = run.conversation;
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;
    let tickets_desk = desk.gateway.ticket_desk();
    let opened = tickets_desk
        .create(
            conversation,
            &lead,
            Some(worked.id),
            a206_runtime::gateway::DeskTicket {
                title: nonce(),
                brief: String::new(),
                acceptance: vec![],
                priority: TicketPriority::Low,
                owner: Party::Agent(peer.clone()),
                child: false,
                links: vec![],
            },
        )
        .unwrap()
        .ticket;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.owner = Party::Agent(desk.agent.clone());
    let handed = desk.ticket(draft).await.ticket;
    // Its own handoff is nothing to tell it (AGT-043).
    desk.hand_off(conversation, &lead, handed.id, &peer, &nonce())
        .await
        .unwrap();
    assert!(desk.deliver().is_empty());

    // Each moved by someone else: it hears on the ticket it works.
    for ticket in [&opened, &handed] {
        let why = nonce();
        desk.status(
            ticket.id,
            StatusChange::Wait(WaitingOn::Outside(why.clone())),
        )
        .await;
        let mut woken = desk.deliver();
        assert_eq!(woken.len(), 1);
        let run = woken.remove(0);
        assert_eq!(run.conversation, conversation);
        let news = next_request(&mut requests).await;
        let body = news.body.to_string();
        let sent = &body[body.rfind("News on ticket").expect("news")..];
        assert!(sent.contains(&worked.key), "{sent}");
        assert!(
            sent.contains(&format!(
                "ticket {} \\\"{}\\\", which you handed out",
                ticket.key, ticket.title
            )),
            "{sent}"
        );
        assert!(sent.contains(&why), "{sent}");
        news.respond(text_response(api, &nonce())).await;
        ended(run).await;
    }

    // Closed, the work it asked for is told once, as asked for.
    let reason = nonce();
    desk.status(
        opened.id,
        StatusChange::Cancel {
            reason: reason.clone(),
        },
    )
    .await;
    let mut woken = desk.deliver();
    assert_eq!(woken.len(), 1);
    let run = woken.remove(0);
    let news = next_request(&mut requests).await;
    let body = news.body.to_string();
    let sent = &body[body.rfind("News on ticket").expect("news")..];
    assert!(sent.contains("which you asked for"), "{sent}");
    assert!(!sent.contains("which you handed out"), "{sent}");
    news.respond(text_response(api, &nonce())).await;
    ended(run).await;

    // Work it opened for the user was handed to no agent: nothing to follow.
    let for_user = tickets_desk
        .create(
            conversation,
            &lead,
            Some(worked.id),
            a206_runtime::gateway::DeskTicket {
                title: nonce(),
                brief: String::new(),
                acceptance: vec![],
                priority: TicketPriority::Low,
                owner: Party::User,
                child: false,
                links: vec![],
            },
        )
        .unwrap()
        .ticket;
    desk.status(for_user.id, StatusChange::Wait(WaitingOn::Outside(nonce())))
        .await;
    assert!(desk.deliver().is_empty());

    // Once it no longer works that ticket, there is nowhere to tell it.
    desk.status(worked.id, StatusChange::Wait(WaitingOn::Outside(nonce())))
        .await;
    desk.status(handed.id, StatusChange::Ready).await;
    assert!(desk.deliver().is_empty());
}

#[tokio::test]
async fn work_in_review_is_set_aside_or_reassigned() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    let reviewer = desk.add_agent(vec![], None, 8).await;
    let owner = desk
        .add_reviewed_agent(vec![], vec![reviewer.clone()], None, 8)
        .await;
    let other = desk.add_agent(vec![], None, 8).await;
    let in_review = || async {
        let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
        draft.owner = Party::Agent(owner.clone());
        draft.acceptance = vec![];
        let ticket = desk.ticket(draft).await.ticket;
        let reply = request(
            &desk.gateway,
            Command::ChangeTicket {
                id: ticket.id,
                expected_revision: Some(ticket.revision),
                change: TicketChange::Submit,
            },
        )
        .await;
        let Reply::Ticket(view) = reply else {
            panic!("{reply:?}");
        };
        assert_eq!(view.ticket.status, TicketStatus::Review);
        assert_eq!(view.ticket.assignee, Party::Agent(reviewer.clone()));
        view.ticket
    };

    // Set aside to wait, or to the backlog: the work is its owner's again.
    let waits = in_review().await;
    desk.status(waits.id, StatusChange::Wait(WaitingOn::Outside(nonce())))
        .await;
    let waited = desk.get(waits.id).await.ticket;
    assert_eq!(waited.status, TicketStatus::Waiting);
    assert_eq!(waited.assignee, Party::Agent(owner.clone()));
    let shelved = in_review().await;
    desk.status(shelved.id, StatusChange::Backlog).await;
    let shelved = desk.get(shelved.id).await.ticket;
    assert_eq!(shelved.status, TicketStatus::Backlog);
    assert_eq!(shelved.assignee, Party::Agent(owner.clone()));

    // Given to another owner: it goes back to work, for them.
    let moved = in_review().await;
    let reply = request(
        &desk.gateway,
        Command::ChangeTicket {
            id: moved.id,
            expected_revision: Some(moved.revision),
            change: TicketChange::Assign {
                to: Party::Agent(other.clone()),
            },
        },
    )
    .await;
    let Reply::Ticket(view) = reply else {
        panic!("{reply:?}");
    };
    assert_eq!(view.ticket.status, TicketStatus::Ready);
    assert_eq!(view.ticket.owner, Party::Agent(other.clone()));
    assert_eq!(view.ticket.assignee, Party::Agent(other));
}

#[tokio::test]
async fn a_review_that_cannot_start_goes_to_the_user_as_a_failure() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    // Its reviewer names no model, so the review has nothing to run on.
    let reviewer = desk.add_agent(vec![], None, 8).await;
    let owner = desk
        .add_reviewed_agent(vec![], vec![reviewer.clone()], None, 8)
        .await;
    let watcher = watch_failures(&desk).await;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.owner = Party::Agent(owner);
    draft.acceptance = vec![];
    let ticket = desk.ticket(draft).await.ticket;
    let reply = request(
        &desk.gateway,
        Command::ChangeTicket {
            id: ticket.id,
            expected_revision: Some(ticket.revision),
            change: TicketChange::Submit,
        },
    )
    .await;
    let Reply::Ticket(view) = reply else {
        panic!("{reply:?}");
    };
    assert_eq!(view.ticket.assignee, Party::Agent(reviewer));
    let mut started = desk.work().await;
    assert_eq!(started.len(), 1);
    ended(started.remove(0)).await;
    let now = desk.get(ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Waiting);
    assert_eq!(now.ticket.waiting, Some(WaitingOn::User));
    assert!(gateway_comment(&now).contains("review could not start"));
    failed_post(&desk, ticket.id, watcher).await;
}

#[tokio::test]
async fn listed_reviewers_keep_the_owner_from_closing_its_own_work() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, None, 1).await;
    // Its only reviewer is disabled, so it can review nothing.
    let manager = desk.add_agent(vec![], None, 8).await;
    desk.disable(&manager).await;
    let owner = desk
        .add_reviewed_agent(vec![], vec![manager], Some(model), 8)
        .await;
    let mut draft = desk.draft(TicketKind::Task, TicketPriority::Normal);
    draft.owner = Party::Agent(owner.clone());
    // A key's opening line with no end hides nothing after its own piece.
    draft.brief = format!("Spot the -----BEGIN PRIVATE KEY----- line {}", nonce());
    let criterion = draft.acceptance[0].clone();
    let ticket = desk.ticket(draft).await.ticket;

    let run = desk.work().await.remove(0);
    let opened = next_request(&mut requests).await;
    let brief = opened.body.to_string();
    assert!(brief.contains(&criterion), "{brief}");
    assert!(!brief.contains("Spot the -----BEGIN"), "{brief}");
    let check = Call::new(
        "ticket_check",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "criterion": ticket.acceptance[0].id,
            "evidence": nonce(),
        }),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&check), ""))
        .await;
    let checked = next_request(&mut requests).await;
    let close = Call::new(
        "ticket_close",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
            "as": "done",
        }),
    );
    checked
        .respond(calls_response(api, std::slice::from_ref(&close), ""))
        .await;
    let refused = next_request(&mut requests).await;
    let answer = result_for(api, &refused.body, &close.id).unwrap();
    assert!(answer.contains("ticket_submit"), "{answer}");
    let submit = Call::new(
        "ticket_submit",
        serde_json::json!({
            "ticket": ticket.key,
            "revision": desk.get(ticket.id).await.ticket.revision,
        }),
    );
    refused
        .respond(calls_response(api, std::slice::from_ref(&submit), ""))
        .await;
    let next = next_request(&mut requests).await;
    let answer = result_for(api, &next.body, &submit.id).unwrap();
    assert!(answer.contains("\"status\":\"review\""), "{answer}");
    next.respond(text_response(api, &nonce())).await;
    ended(run).await;
    // With no reviewer that can take it, the user reviews it.
    let sent = desk.get(ticket.id).await.ticket;
    assert_eq!(sent.status, TicketStatus::Review);
    assert_eq!(sent.assignee, Party::User);
}

#[tokio::test]
async fn an_agent_out_of_todays_tokens_starts_nothing_more_on_the_project() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 3).await;
    let budget = |tokens: u64, before: Option<u64>| {
        let staffing = Staffing {
            daily_tokens: Some(tokens),
            default: true,
            ..staffing(&desk.agent, desk.project)
        };
        let expected = Staffing {
            daily_tokens: before,
            ..staffing.clone()
        };
        request(
            &desk.gateway,
            Command::SetStaffing {
                staffing,
                expected: Some(expected),
            },
        )
    };
    assert_eq!(budget(10, None).await, Reply::Ok);

    // One run reports 9 input and 1 output token: the day's 10 are used.
    let first = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::High))
        .await;
    let mut started = desk.work().await;
    let run = started.remove(0);
    assert_eq!(run.ticket, first.ticket.id);
    next_request(&mut requests)
        .await
        .respond(text_response_reporting(api, &nonce(), 9))
        .await;
    let conversation = run.conversation;
    ended(run).await;

    // The next ticket goes to the user with the reason (AUTH-052)...
    let second = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await;
    assert!(desk.work().await.is_empty());
    let now = desk.get(second.ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Waiting);
    assert_eq!(now.ticket.waiting, Some(WaitingOn::User));
    assert!(gateway_comment(&now).contains("used its tokens for today"));
    // ...and no message starts a run in the agent's conversation.
    // Refused before any request: a run that started would wait for one.
    let refused = tokio::time::timeout(PATIENCE, send(&desk.gateway, conversation))
        .await
        .expect("the message was refused at once")
        .unwrap();
    assert!(
        matches!(&refused, Reply::Error(report) if report.message.contains("used its tokens for today")),
        "{refused:?}"
    );

    // A larger budget lets it work again.
    assert_eq!(budget(100, Some(10)).await, Reply::Ok);
    desk.status(second.ticket.id, StatusChange::Ready).await;
    let mut started = desk.work().await;
    let run = started.remove(0);
    assert_eq!(run.ticket, second.ticket.id);
    // A response that reports no usage cannot be measured: the run fails
    // (AUTH-051) and the day is treated as used up, however much budget
    // is left.
    next_request(&mut requests)
        .await
        .respond(text_response(api, &nonce()))
        .await;
    ended(run).await;
    let now = desk.get(second.ticket.id).await;
    assert_eq!(now.ticket.waiting, Some(WaitingOn::User));
    assert!(
        gateway_comment(&now).contains("failed"),
        "{}",
        gateway_comment(&now)
    );
    let third = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await;
    assert!(desk.work().await.is_empty());
    assert_eq!(
        desk.get(third.ticket.id).await.ticket.waiting,
        Some(WaitingOn::User)
    );

    // Without a daily budget nothing is held back.
    let unbounded = Staffing {
        default: true,
        ..staffing(&desk.agent, desk.project)
    };
    let reply = request(
        &desk.gateway,
        Command::SetStaffing {
            staffing: unbounded,
            expected: Some(Staffing {
                daily_tokens: Some(100),
                default: true,
                ..staffing(&desk.agent, desk.project)
            }),
        },
    )
    .await;
    assert_eq!(reply, Reply::Ok);
    desk.status(third.ticket.id, StatusChange::Ready).await;
    let mut started = desk.work().await;
    assert_eq!(started.remove(0).ticket, third.ticket.id);
}

#[tokio::test]
async fn a_summary_spends_its_agents_day() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 1).await;
    let staffing = Staffing {
        daily_tokens: Some(100),
        default: true,
        ..staffing(&desk.agent, desk.project)
    };
    let expected = Staffing {
        daily_tokens: None,
        ..staffing.clone()
    };
    let reply = request(
        &desk.gateway,
        Command::SetStaffing {
            staffing,
            expected: Some(expected),
        },
    )
    .await;
    assert_eq!(reply, Reply::Ok);
    desk.ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await;
    let run = desk.work().await.remove(0);
    let conversation = run.conversation;
    next_request(&mut requests)
        .await
        .respond(text_response_reporting(api, &nonce(), 1))
        .await;
    ended(run).await;
    let asked = send(&desk.gateway, conversation);
    next_request(&mut requests)
        .await
        .respond(text_response_reporting(api, &nonce(), 1))
        .await;
    finished(asked).await;

    // Four tokens so far; the summary reports 200 more.
    let compaction = {
        let gateway = desk.gateway.clone();
        tokio::spawn(async move {
            request(
                &gateway,
                Command::CompactThread {
                    thread: conversation,
                },
            )
            .await
        })
    };
    next_request(&mut requests)
        .await
        .respond(text_response_reporting(api, &nonce(), 200))
        .await;
    let compacted = compaction.await.unwrap();
    assert!(matches!(compacted, Reply::Thread(_)), "{compacted:?}");
    // Refused before any request: a run that started would wait for one.
    let refused = tokio::time::timeout(PATIENCE, send(&desk.gateway, conversation))
        .await
        .expect("the message was refused at once")
        .unwrap();
    assert!(
        matches!(&refused, Reply::Error(report) if report.message.contains("used its tokens for today")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn another_conversations_unmeasured_reply_does_not_fail_a_measured_run() {
    let (state, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(workspace.path(), gateway, Some(model), 2).await;
    let staffing = Staffing {
        daily_tokens: Some(1000),
        default: true,
        ..staffing(&desk.agent, desk.project)
    };
    let expected = Staffing {
        daily_tokens: None,
        ..staffing.clone()
    };
    let reply = request(
        &desk.gateway,
        Command::SetStaffing {
            staffing,
            expected: Some(expected),
        },
    )
    .await;
    assert_eq!(reply, Reply::Ok);
    let one = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::High))
        .await;
    let two = desk
        .ticket(desk.draft(TicketKind::Task, TicketPriority::Normal))
        .await;
    let mut started = desk.work().await;
    assert_eq!(started.len(), 2);
    let (first, second) = (
        next_request(&mut requests).await,
        next_request(&mut requests).await,
    );
    let (unmeasured, measured) = if first.body.to_string().contains(&one.ticket.key) {
        (first, second)
    } else {
        (second, first)
    };
    let run_of = |ticket: Id, started: &mut Vec<StartedTicket>| {
        let at = started.iter().position(|s| s.ticket == ticket).unwrap();
        started.remove(at)
    };
    // The first conversation's reply reports nothing, and finishes first.
    unmeasured.respond(text_response(api, &nonce())).await;
    ended(run_of(one.ticket.id, &mut started)).await;
    assert_eq!(
        desk.get(one.ticket.id).await.ticket.waiting,
        Some(WaitingOn::User)
    );
    // The second, measured, completes as usual.
    measured
        .respond(text_response_reporting(api, &nonce(), 3))
        .await;
    ended(run_of(two.ticket.id, &mut started)).await;
    let now = desk.get(two.ticket.id).await;
    assert_eq!(now.ticket.status, TicketStatus::Active);
    assert!(gateway_comment(&now).contains("without changing"));
}
