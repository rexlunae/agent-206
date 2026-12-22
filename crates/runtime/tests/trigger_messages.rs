//! Send-message triggers (TRG-080 – TRG-082) run their message in one of
//! the target agent's conversations against a scripted provider. Every
//! identifier, text and model is generated at runtime. Agents add their
//! own triggers here too (TRG-060, TRG-061).
mod support;

use a206_core::{
    schedule::{self, Schedule},
    tickets::{Party, TicketChange, TicketDraft, TicketKind, TicketPriority},
    triggers::{
        FiringOutcome, MAX_AGENT_TRIGGERS, MAX_MESSAGE, TicketChangeKind, TicketFilter, Trigger,
        TriggerAction, TriggerAuthor, TriggerDraft, TriggerSource,
    },
    *,
};
use a206_runtime::gateway::{AgentAction, Gateway};
use std::collections::BTreeSet;
use std::time::Duration;
use support::*;

struct Desk {
    gateway: Gateway,
    project: Id,
    agent: String,
    conversation: Id,
    workspace: tempfile::TempDir,
}

impl Desk {
    /// A project with an agent staffed on it, running on `model`, and one
    /// conversation of that agent.
    async fn open(gateway: Gateway, model: ModelKey) -> Self {
        let workspace = tempfile::tempdir().unwrap();
        let Reply::Project(project) = request(
            &gateway,
            Command::CreateProject {
                name: nonce(),
                root: workspace.path().to_path_buf(),
                create: false,
            },
        )
        .await
        else {
            panic!("project creation failed");
        };
        trust_project(&gateway, &project).await;
        let agent = format!("a{}", &nonce()[..12]);
        let draft = AgentDraft {
            id: agent.clone(),
            name: nonce(),
            role: nonce(),
            personality: None,
            function: Function::Code,
            instructions: String::new(),
            model: Some(AgentModel {
                model: model.model,
                connection: None,
            }),
            helper_models: vec![],
            capabilities: None,
            everywhere: Default::default(),
            tool_permissions: Default::default(),
            routes: vec![],
            reviewers: vec![],
            skills: vec![],
            max_active: 1,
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
        let staffing = Staffing {
            agent: agent.clone(),
            project: project.id,
            capabilities: BTreeSet::new(),
            // Allowed by the user, yet each add still asks (TRG-060).
            tool_permissions: [("trigger_add".to_owned(), ToolPermission::Allow)].into(),
            budget: ToolBudget::default(),
            daily_tokens: None,
            default: false,
        };
        let staffed = request(
            &gateway,
            Command::SetStaffing {
                staffing,
                expected: None,
            },
        )
        .await;
        assert_eq!(staffed, Reply::Ok);
        let Reply::Thread(conversation) = request(
            &gateway,
            Command::StartAgentConversation {
                project: project.id,
                agent: agent.clone(),
                title: nonce(),
            },
        )
        .await
        else {
            panic!("agent conversation refused");
        };
        Self {
            gateway,
            project: project.id,
            agent,
            conversation: conversation.id,
            workspace,
        }
    }

    /// Grant the agent `capabilities` on the project.
    async fn staff(&self, capabilities: &[Capability]) {
        // As the gateway keeps it, which may differ from what was sent.
        let expected = self
            .gateway
            .snapshot()
            .unwrap()
            .staffing
            .into_iter()
            .find(|s| s.project == self.project && s.agent == self.agent)
            .unwrap();
        let staffing = Staffing {
            capabilities: capabilities.iter().copied().collect(),
            ..expected.clone()
        };
        let saved = request(
            &self.gateway,
            Command::SetStaffing {
                staffing: staffing.clone(),
                expected: Some(expected),
            },
        )
        .await;
        assert_eq!(saved, Reply::Ok);
    }

    fn draft(&self, source: TriggerSource, text: &str) -> TriggerDraft {
        TriggerDraft {
            name: nonce(),
            project: self.project,
            agent: self.agent.clone(),
            source,
            action: TriggerAction::SendMessage {
                conversation: self.conversation,
                text: text.to_owned(),
                deliver_to: None,
            },
        }
    }

    async fn add(&self, draft: TriggerDraft) -> Reply {
        request(&self.gateway, Command::AddTrigger { draft }).await
    }

    async fn fire(&self, id: Id) -> Trigger {
        match request(&self.gateway, Command::FireTrigger { id }).await {
            Reply::Trigger(trigger) => *trigger,
            other => panic!("not fired: {other:?}"),
        }
    }

    /// The trigger as it is now.
    async fn latest(&self, id: Id) -> Trigger {
        let Reply::Triggers(page) = request(
            &self.gateway,
            Command::Triggers {
                project: Some(self.project),
                after: None,
            },
        )
        .await
        else {
            panic!("no triggers");
        };
        page.triggers.into_iter().find(|t| t.id == id).unwrap()
    }

    /// Every trigger of the project.
    async fn listed(&self) -> Vec<Trigger> {
        let Reply::Triggers(page) = request(
            &self.gateway,
            Command::Triggers {
                project: Some(self.project),
                after: None,
            },
        )
        .await
        else {
            panic!("no triggers");
        };
        page.triggers
    }

    /// The trigger once its latest firing has ended.
    async fn ended(&self, id: Id) -> Trigger {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let Reply::Triggers(page) = request(
                    &self.gateway,
                    Command::Triggers {
                        project: Some(self.project),
                        after: None,
                    },
                )
                .await
                else {
                    panic!("no triggers");
                };
                let trigger = page.triggers.into_iter().find(|t| t.id == id).unwrap();
                if trigger
                    .last
                    .as_ref()
                    .is_some_and(|last| last.ended.is_some())
                {
                    return trigger;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(wait("the firing to end"))
    }
}

fn hourly() -> TriggerSource {
    TriggerSource::Clock {
        schedule: Schedule::Every {
            seconds: 3600,
            anchor: None,
        },
    }
}

fn kind(reply: Reply) -> Option<ErrorKind> {
    match reply {
        Reply::Error(report) => Some(report.kind),
        _ => None,
    }
}

/// TRG-080 – TRG-082: the message runs in the agent's conversation like a
/// typed one, names the trigger and the firing, and the firing records how
/// the run ended.
#[tokio::test]
async fn a_message_trigger_runs_its_message_in_the_agents_conversation() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(gateway, model).await;
    let text = nonce();
    let Reply::Trigger(added) = desk.add(desk.draft(hourly(), &text)).await else {
        panic!("trigger refused");
    };
    let fired = desk.fire(added.id).await;
    let firing = fired.last.clone().unwrap();
    assert_eq!(firing.outcome, FiringOutcome::Running);

    let opened = next_request(&mut requests).await;
    let body = opened.body.to_string();
    assert!(body.contains(&text), "{body}");
    assert!(body.contains(&added.id.to_string()), "{body}");
    assert!(body.contains(&firing.id.to_string()), "{body}");
    opened.respond(text_response(api, &nonce())).await;

    let ended = desk.ended(added.id).await;
    let last = ended.last.unwrap();
    assert_eq!(last.id, firing.id);
    assert_eq!(last.outcome, FiringOutcome::Complete);
    assert_eq!(last.delivery, None);
    let Reply::TriggerFirings(firings) =
        request(&desk.gateway, Command::TriggerFirings { id: added.id }).await
    else {
        panic!("no firings");
    };
    assert_eq!(firings.len(), 1);
    assert_eq!(firings[0].outcome, FiringOutcome::Complete);
}

/// TRG-081: a conversation already running refuses the firing with a
/// conflict; nothing is queued.
#[tokio::test]
async fn a_busy_conversation_refuses_the_firing() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(gateway, model).await;
    let Reply::Trigger(added) = desk.add(desk.draft(hourly(), &nonce())).await else {
        panic!("trigger refused");
    };
    let typed = send(&desk.gateway, desk.conversation);
    let held = next_request(&mut requests).await;
    let fired = desk.fire(added.id).await;
    let Some(FiringOutcome::Refused(report)) = fired.last.map(|last| last.outcome) else {
        panic!("not refused");
    };
    assert_eq!(report.kind, ErrorKind::Conflict);
    held.respond(text_response(api, &nonce())).await;
    finished(typed).await;
    // Nothing waited for the conversation to be free.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), requests.recv())
            .await
            .is_err()
    );
}

/// TRG-080: the conversation must be one of the target agent's in the
/// trigger's project, and a destination one the messengers can post to.
#[tokio::test]
async fn a_message_trigger_names_its_agents_conversation() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(gateway, model).await;
    let Reply::Thread(plain) = request(
        &desk.gateway,
        Command::CreateThread {
            title: nonce(),
            mode: Mode::Chat,
        },
    )
    .await
    else {
        panic!("no conversation");
    };
    let mut elsewhere = desk.draft(hourly(), &nonce());
    let TriggerAction::SendMessage { conversation, .. } = &mut elsewhere.action else {
        unreachable!()
    };
    *conversation = plain.id;
    assert_eq!(
        kind(desk.add(elsewhere).await),
        Some(ErrorKind::InvalidRequest)
    );
    let mut nowhere = desk.draft(hourly(), &nonce());
    let TriggerAction::SendMessage { deliver_to, .. } = &mut nowhere.action else {
        unreachable!()
    };
    *deliver_to = Some(nonce());
    assert_eq!(
        kind(desk.add(nowhere).await),
        Some(ErrorKind::InvalidRequest)
    );
    assert_eq!(
        kind(desk.add(desk.draft(hourly(), " ")).await),
        Some(ErrorKind::InvalidRequest)
    );
}

/// TRG-040, TRG-082: a ticket change sends the agent the message with what
/// changed under its heading.
#[tokio::test]
async fn a_ticket_change_sends_the_message_with_what_changed() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(gateway, model).await;
    let source = TriggerSource::TicketEvent {
        on: [TicketChangeKind::Opened].into(),
        filter: TicketFilter::default(),
    };
    let text = nonce();
    let Reply::Trigger(added) = desk.add(desk.draft(source, &text)).await else {
        panic!("trigger refused");
    };
    let draft = TicketDraft {
        project: desk.project,
        kind: TicketKind::Task,
        title: nonce(),
        brief: nonce(),
        acceptance: vec![],
        priority: TicketPriority::Normal,
        owner: Party::User,
        parent: None,
        depends_on: BTreeSet::new(),
        links: vec![],
        backlog: false,
    };
    let Reply::Ticket(ticket) = request(&desk.gateway, Command::OpenTicket { draft }).await else {
        panic!("no ticket");
    };
    assert!(desk.gateway.answer_ticket_changes().unwrap());
    let opened = next_request(&mut requests).await;
    let body = opened.body.to_string();
    assert!(body.contains(&text), "{body}");
    assert!(body.contains("From a ticket change"), "{body}");
    assert!(body.contains(&ticket.ticket.key), "{body}");
    opened.respond(text_response(api, &nonce())).await;
    let ended = desk.ended(added.id).await;
    assert_eq!(ended.last.unwrap().outcome, FiringOutcome::Complete);
}

/// TRG-041: a ticket the agent changes from a run a trigger sent carries
/// that firing's chain, so the trigger does not answer its own run's
/// changes, which would fire it for ever.
#[tokio::test]
async fn ticket_changes_from_a_triggered_run_carry_its_chain() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(gateway, model).await;
    let source = TriggerSource::TicketEvent {
        on: [TicketChangeKind::Commented].into(),
        filter: TicketFilter::default(),
    };
    let Reply::Trigger(added) = desk.add(desk.draft(source, &nonce())).await else {
        panic!("trigger refused");
    };
    let draft = TicketDraft {
        project: desk.project,
        kind: TicketKind::Task,
        title: nonce(),
        brief: nonce(),
        acceptance: vec![],
        priority: TicketPriority::Normal,
        owner: Party::Agent(desk.agent.clone()),
        parent: None,
        depends_on: BTreeSet::new(),
        links: vec![],
        backlog: true,
    };
    let Reply::Ticket(ticket) = request(&desk.gateway, Command::OpenTicket { draft }).await else {
        panic!("no ticket");
    };
    let commented = request(
        &desk.gateway,
        Command::ChangeTicket {
            id: ticket.ticket.id,
            expected_revision: None,
            change: TicketChange::Comment(nonce()),
        },
    )
    .await;
    assert!(matches!(commented, Reply::Ticket(_)), "{commented:?}");
    assert!(desk.gateway.answer_ticket_changes().unwrap());
    // The run comments on the ticket.
    let opened = next_request(&mut requests).await;
    let comment = Call::new(
        "ticket_comment",
        serde_json::json!({"ticket": ticket.ticket.key, "text": nonce()}),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&comment), ""))
        .await;
    let opened = next_request(&mut requests).await;
    let result = result_for(api, &opened.body, &comment.id).unwrap();
    opened.respond(text_response(api, &nonce())).await;
    let ended = desk.ended(added.id).await;
    let first = ended.last.unwrap();
    assert_eq!(first.outcome, FiringOutcome::Complete, "{result}");
    let Reply::Ticket(after) = request(
        &desk.gateway,
        Command::Ticket {
            id: ticket.ticket.id,
        },
    )
    .await
    else {
        panic!("no ticket");
    };
    assert!(
        after.ticket.revision > ticket.ticket.revision + 1,
        "the run's comment was not made: {result}"
    );
    // That comment is the firing's own doing: the trigger does not answer it.
    assert!(!desk.gateway.answer_ticket_changes().unwrap());
    assert_eq!(desk.latest(added.id).await.last.unwrap().id, first.id);
}

/// TRG-092: triggers are listed in pages that each fit one reply, however
/// long their messages are, and the pages together list every trigger once.
#[tokio::test]
async fn long_triggers_are_listed_in_pages_that_fit_a_reply() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(gateway, model).await;
    let longest = MAX_MESSAGE - 2048;
    let mut added = vec![];
    // More than one reply frame of messages in all.
    let count = a206_protocol::MAX_FRAME / longest + 2;
    for _ in 0..count {
        let text: String = nonce().chars().cycle().take(longest).collect();
        let Reply::Trigger(trigger) = desk.add(desk.draft(hourly(), &text)).await else {
            panic!("trigger refused");
        };
        added.push(trigger.id);
    }
    let mut listed = vec![];
    let mut pages = 0;
    let mut after = None;
    loop {
        let Reply::Triggers(page) = request(
            &desk.gateway,
            Command::Triggers {
                project: Some(desk.project),
                after,
            },
        )
        .await
        else {
            panic!("no triggers");
        };
        pages += 1;
        assert!(!page.triggers.is_empty());
        let bytes = rmp_serde::to_vec_named(&Reply::Triggers(page.clone())).unwrap();
        assert!(bytes.len() < a206_protocol::MAX_FRAME, "{}", bytes.len());
        listed.extend(page.triggers.iter().map(|t| t.id));
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert!(pages > 1);
    // Each once, in creation order (ties, within one second, by ID).
    let mut sorted = added.clone();
    sorted.sort();
    let mut seen = listed.clone();
    seen.sort();
    seen.dedup();
    assert_eq!(seen, sorted);
    assert_eq!(listed.len(), added.len());
}

/// TRG-041, TRG-081: of two firings for one idle conversation, the second
/// is refused before it is sent, and leaves the first run's chain alone.
#[tokio::test]
async fn a_second_firing_for_a_claimed_conversation_is_refused() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(gateway, model).await;
    let source = || TriggerSource::TicketEvent {
        on: [TicketChangeKind::Commented].into(),
        filter: TicketFilter::default(),
    };
    let mut ids = vec![];
    for _ in 0..2 {
        let Reply::Trigger(added) = desk.add(desk.draft(source(), &nonce())).await else {
            panic!("trigger refused");
        };
        ids.push(added.id);
    }
    let draft = TicketDraft {
        project: desk.project,
        kind: TicketKind::Task,
        title: nonce(),
        brief: nonce(),
        acceptance: vec![],
        priority: TicketPriority::Normal,
        owner: Party::Agent(desk.agent.clone()),
        parent: None,
        depends_on: BTreeSet::new(),
        links: vec![],
        backlog: true,
    };
    let Reply::Ticket(ticket) = request(&desk.gateway, Command::OpenTicket { draft }).await else {
        panic!("no ticket");
    };
    let commented = request(
        &desk.gateway,
        Command::ChangeTicket {
            id: ticket.ticket.id,
            expected_revision: None,
            change: TicketChange::Comment(nonce()),
        },
    )
    .await;
    assert!(matches!(commented, Reply::Ticket(_)), "{commented:?}");
    // Both answer the comment in one pass, before either run starts.
    assert!(desk.gateway.answer_ticket_changes().unwrap());
    let mut running = None;
    let mut refused = 0;
    for id in &ids {
        let last = desk.latest(*id).await.last.unwrap();
        match last.outcome {
            FiringOutcome::Running => running = Some((*id, last.id)),
            FiringOutcome::Refused(report) => {
                assert_eq!(report.kind, ErrorKind::Conflict);
                refused += 1;
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(refused, 1);
    let (first, firing) = running.expect("neither firing went on");
    // The run that went on comments on the ticket, carrying its chain.
    let opened = next_request(&mut requests).await;
    let comment = Call::new(
        "ticket_comment",
        serde_json::json!({"ticket": ticket.ticket.key, "text": nonce()}),
    );
    opened
        .respond(calls_response(api, std::slice::from_ref(&comment), ""))
        .await;
    let opened = next_request(&mut requests).await;
    opened.respond(text_response(api, &nonce())).await;
    let ended = desk.ended(first).await;
    assert_eq!(ended.last.unwrap().outcome, FiringOutcome::Complete);
    // The other trigger may answer that comment; the first never does.
    if desk.gateway.answer_ticket_changes().unwrap() {
        let opened = next_request(&mut requests).await;
        opened.respond(text_response(api, &nonce())).await;
        let other = ids.iter().find(|id| **id != first).unwrap();
        desk.ended(*other).await;
    }
    assert_eq!(desk.latest(first).await.last.unwrap().id, firing);
}

/// TRG-060: an agent adds a trigger for itself only once the user approves
/// that exact call; its message goes into the conversation it holds.
#[tokio::test]
async fn an_agent_adds_a_trigger_only_with_the_users_approval() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(gateway, model).await;
    let task = send(&desk.gateway, desk.conversation);
    let first = next_request(&mut requests).await;
    let tools = offered(api, &first.body);
    for tool in ["trigger_add", "trigger_list", "trigger_remove"] {
        assert!(tools.iter().any(|t| t == tool), "{tool} is not offered");
    }
    let name = nonce();
    let message = nonce();
    let add = Call::new(
        "trigger_add",
        serde_json::json!({"name": name, "every_seconds": 3600, "message": message}),
    );
    first
        .respond(calls_response(api, std::slice::from_ref(&add), ""))
        .await;
    let thread = || {
        desk.gateway
            .snapshot()
            .unwrap()
            .threads
            .into_iter()
            .find(|t| t.id == desk.conversation)
            .unwrap()
    };
    let approval = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(request) = thread().approvals.first() {
                return request.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(wait("an approval request"));
    assert_eq!(approval.tool, "trigger_add");
    // Nothing is added before the user says yes.
    assert!(desk.listed().await.is_empty());
    let resolved = request(
        &desk.gateway,
        Command::ResolveApproval {
            thread: desk.conversation,
            approval: approval.id,
            digest: approval.digest.clone(),
            decision: ApprovalDecision::Approve,
        },
    )
    .await;
    assert_eq!(resolved, Reply::Ok);
    let second = next_request(&mut requests).await;
    let result = result_for(api, &second.body, &add.id).unwrap();
    assert!(result.contains("\"added_by\":\"you\""), "{result}");
    second.respond(text_response(api, &nonce())).await;
    finished(task).await;
    let listed = desk.listed().await;
    assert_eq!(listed.len(), 1);
    let trigger = &listed[0];
    assert_eq!(trigger.name, name);
    assert_eq!(trigger.agent, desk.agent);
    assert_eq!(trigger.author, TriggerAuthor::Agent(desk.agent.clone()));
    assert_eq!(
        trigger.action,
        TriggerAction::SendMessage {
            conversation: desk.conversation,
            text: message,
            deliver_to: None,
        }
    );
}

/// TRG-061: an agent holds at most 16 triggers it added, lists the user's
/// triggers that target it, and removes only its own.
#[tokio::test]
async fn an_agent_holds_a_bounded_number_and_removes_only_its_own() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(gateway, model).await;
    let Reply::Trigger(users) = desk.add(desk.draft(hourly(), &nonce())).await else {
        panic!("trigger refused");
    };
    let tools = desk.gateway.trigger_desk();
    let add = || {
        tools.add(
            desk.conversation,
            &desk.agent,
            nonce(),
            hourly(),
            AgentAction::Message(nonce()),
        )
    };
    let mut mine = vec![];
    for _ in 0..MAX_AGENT_TRIGGERS {
        mine.push(add().unwrap().id);
    }
    let refused = add().unwrap_err();
    assert_eq!(
        a206_runtime::error::report(&refused).kind,
        ErrorKind::Conflict
    );
    // The user's trigger is listed with the agent's.
    let listed = tools.list(desk.conversation, &desk.agent).unwrap();
    assert_eq!(listed.len(), MAX_AGENT_TRIGGERS + 1);
    assert!(listed.iter().any(|t| t.id == users.id));
    // But stays.
    let denied = tools
        .remove(desk.conversation, &desk.agent, users.id)
        .unwrap_err();
    assert_eq!(
        a206_runtime::error::report(&denied).kind,
        ErrorKind::PermissionDenied
    );
    tools
        .remove(desk.conversation, &desk.agent, mine[0])
        .unwrap();
    // One place is free again.
    add().unwrap();
    // Another agent's name is refused: the conversation is not its.
    let other = format!("a{}", &nonce()[..12]);
    assert!(
        tools
            .add(
                desk.conversation,
                &other,
                nonce(),
                hourly(),
                AgentAction::Message(nonce()),
            )
            .is_err()
    );
}

/// TRG-061: an agent with triggers targeting it cannot be deleted, so a
/// later agent with its ID never inherits them, as their target or as the
/// agent that may remove them.
#[tokio::test]
async fn an_agent_with_triggers_cannot_be_deleted() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(gateway, model).await;
    let added = desk
        .gateway
        .trigger_desk()
        .add(
            desk.conversation,
            &desk.agent,
            nonce(),
            hourly(),
            AgentAction::Message(nonce()),
        )
        .unwrap();
    let staffing = desk
        .gateway
        .snapshot()
        .unwrap()
        .staffing
        .into_iter()
        .find(|s| s.agent == desk.agent)
        .unwrap();
    let removed = request(
        &desk.gateway,
        Command::RemoveStaffing { expected: staffing },
    )
    .await;
    assert_eq!(removed, Reply::Ok);
    let delete = || async {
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
        request(
            &desk.gateway,
            Command::DeleteAgent {
                id: desk.agent.clone(),
                expected_digest: agent.digest,
            },
        )
        .await
    };
    assert_eq!(kind(delete().await), Some(ErrorKind::Conflict));
    let removed = request(&desk.gateway, Command::RemoveTrigger { id: added.id }).await;
    assert_eq!(removed, Reply::Ok);
    assert_eq!(delete().await, Reply::Ok);
}

fn heartbeat() -> TriggerSource {
    TriggerSource::Heartbeat {
        schedule: Schedule::Every {
            seconds: 3600,
            anchor: None,
        },
    }
}

/// TRG-020 – TRG-022: a heartbeat reads HEARTBEAT.md as the agent's
/// staffing allows when it fires; a missing file or grant refuses, a blank
/// one fires quiet, and a reply of exactly HEARTBEAT_OK is quiet too.
#[tokio::test]
async fn a_heartbeat_sends_its_checklist_as_the_staffing_allows() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let api = ProviderApi::OpenAi;
    let (model, mut requests) = connect(&gateway, api).await;
    let desk = Desk::open(gateway, model).await;
    // A heartbeat's message may leave its text out; the source supplies it.
    let Reply::Trigger(added) = desk.add(desk.draft(heartbeat(), "")).await else {
        panic!("heartbeat refused");
    };
    let id = added.id;
    let refused = |trigger: Trigger| match trigger.last.map(|last| last.outcome) {
        Some(FiringOutcome::Refused(report)) => report.kind,
        other => panic!("not refused: {other:?}"),
    };
    let fire = |desk: &Desk| {
        let desk_gateway = desk.gateway.clone();
        async move {
            let Reply::Trigger(fired) = request(&desk_gateway, Command::FireTrigger { id }).await
            else {
                panic!("not fired");
            };
            fired.last.unwrap().id
        }
    };

    // Without ReadWorkspace on the project, nothing is read.
    let path = desk.workspace.path().join("HEARTBEAT.md");
    std::fs::write(&path, format!("- {}\n", nonce())).unwrap();
    fire(&desk).await;
    assert_eq!(refused(desk.ended(id).await), ErrorKind::PermissionDenied);
    desk.staff(&[Capability::ReadWorkspace]).await;

    // No checklist: refused. A blank one: quiet, and nothing is sent.
    std::fs::remove_file(&path).unwrap();
    fire(&desk).await;
    assert_eq!(refused(desk.ended(id).await), ErrorKind::NotFound);
    std::fs::write(&path, " \n").unwrap();
    fire(&desk).await;
    assert_eq!(
        desk.ended(id).await.last.unwrap().outcome,
        FiringOutcome::Quiet
    );
    // Blank as far as it was read, with more after: refused.
    let limit = a206_runtime::instructions::MAX_FILE;
    std::fs::write(&path, format!("{}- {}", " ".repeat(limit), nonce())).unwrap();
    fire(&desk).await;
    assert_eq!(refused(desk.ended(id).await), ErrorKind::InvalidRequest);
    assert!(requests.try_recv().is_err(), "a model was asked");

    // A checklist is sent with what to do; exactly HEARTBEAT_OK is quiet.
    let item = nonce();
    std::fs::write(&path, format!("- check {item}\n")).unwrap();
    let firing = fire(&desk).await;
    let opened = next_request(&mut requests).await;
    let body = opened.body.to_string();
    for part in [item.as_str(), schedule::HEARTBEAT_OK, &firing.to_string()] {
        assert!(body.contains(part), "{body}");
    }
    opened
        .respond(text_response(
            api,
            &format!(" {} \n", schedule::HEARTBEAT_OK),
        ))
        .await;
    let ended = desk.ended(id).await.last.unwrap();
    assert_eq!((ended.id, ended.outcome), (firing, FiringOutcome::Quiet));

    // Anything else needs attention.
    fire(&desk).await;
    let alert = format!("{} {}", schedule::HEARTBEAT_OK, nonce());
    next_request(&mut requests)
        .await
        .respond(text_response(api, &alert))
        .await;
    assert_eq!(
        desk.ended(id).await.last.unwrap().outcome,
        FiringOutcome::Complete
    );
    // The staffing is read again when it fires.
    desk.staff(&[]).await;
    fire(&desk).await;
    assert_eq!(refused(desk.ended(id).await), ErrorKind::PermissionDenied);
}

/// TRG-070, TRG-060: a heartbeat with an open-ticket action puts the
/// checklist in the ticket's brief; an agent cannot add a heartbeat.
#[tokio::test]
async fn a_heartbeat_opens_a_ticket_with_its_checklist() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, _requests) = connect(&gateway, ProviderApi::OpenAi).await;
    let desk = Desk::open(gateway, model).await;
    desk.staff(&[Capability::ReadWorkspace]).await;
    let item = nonce();
    std::fs::write(
        desk.workspace.path().join("HEARTBEAT.md"),
        format!("- check {item}\n"),
    )
    .unwrap();
    let brief = nonce();
    let draft = TriggerDraft {
        action: TriggerAction::OpenTicket {
            template: a206_core::triggers::TicketTemplate {
                kind: TicketKind::Task,
                title: nonce(),
                brief: brief.clone(),
                acceptance: vec![],
                priority: TicketPriority::Normal,
                parent: None,
                links: vec![],
            },
            coalesce: true,
        },
        ..desk.draft(heartbeat(), "")
    };
    // Its brief leaves room for the checklist.
    let mut long = draft.clone();
    let TriggerAction::OpenTicket { template, .. } = &mut long.action else {
        unreachable!()
    };
    template.brief = "b".repeat(a206_core::tickets::MAX_BRIEF - 1024);
    assert_eq!(kind(desk.add(long).await), Some(ErrorKind::InvalidRequest));
    let Reply::Trigger(added) = desk.add(draft).await else {
        panic!("heartbeat refused");
    };
    desk.fire(added.id).await;
    let Some(FiringOutcome::Opened { ticket }) = desk.ended(added.id).await.last.map(|l| l.outcome)
    else {
        panic!("no ticket opened");
    };
    let Reply::Ticket(view) = request(&desk.gateway, Command::Ticket { id: ticket }).await else {
        panic!("no ticket");
    };
    assert!(
        view.ticket.brief.starts_with(&brief),
        "{}",
        view.ticket.brief
    );
    assert!(view.ticket.brief.contains(&item), "{}", view.ticket.brief);
    assert!(
        view.ticket.brief.contains("HEARTBEAT.md"),
        "{}",
        view.ticket.brief
    );
}
