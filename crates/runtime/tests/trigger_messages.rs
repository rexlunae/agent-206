//! Send-message triggers (TRG-080 – TRG-082) run their message in one of
//! the target agent's conversations against a scripted provider. Every
//! identifier, text and model is generated at runtime.
mod support;

use a206_core::{
    schedule::Schedule,
    tickets::{Party, TicketChange, TicketDraft, TicketKind, TicketPriority},
    triggers::{
        FiringOutcome, MAX_MESSAGE, TicketChangeKind, TicketFilter, Trigger, TriggerAction,
        TriggerDraft, TriggerSource,
    },
    *,
};
use a206_runtime::gateway::Gateway;
use std::collections::BTreeSet;
use std::time::Duration;
use support::*;

struct Desk {
    gateway: Gateway,
    project: Id,
    agent: String,
    conversation: Id,
    _workspace: tempfile::TempDir,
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
                root: workspace.path().to_string_lossy().into_owned(),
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
            model: Some(AgentModel {
                model: model.model,
                connection: None,
            }),
            helper_models: vec![],
            capabilities: None,
            routes: vec![],
            reviewers: vec![],
            skills: vec![],
            max_active: 1,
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
            tool_permissions: Default::default(),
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
            _workspace: workspace,
        }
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
