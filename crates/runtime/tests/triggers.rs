//! Triggers through the gateway's typed commands (docs/spec/triggers.md).
use a206_core::{
    AgentDraft, Command, ErrorKind, Function, Id, Reply, Schedule, Staffing, ToolBudget,
    tickets::{
        Actor, Party, Requester, StatusChange, TicketChange, TicketEvent, TicketKind,
        TicketPriority, TicketStatus, TicketView,
    },
    triggers::{
        FIRED_AGAIN, FiringOutcome, MAX_TRIGGERS, TicketTemplate, Trigger, TriggerAction,
        TriggerDraft, TriggerSource,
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

fn trigger(reply: Reply) -> Trigger {
    match reply {
        Reply::Trigger(trigger) => *trigger,
        other => panic!("expected a trigger, got {other:?}"),
    }
}

fn view(reply: Reply) -> TicketView {
    match reply {
        Reply::Ticket(view) => *view,
        other => panic!("expected a ticket, got {other:?}"),
    }
}

fn outcome(trigger: &Trigger) -> FiringOutcome {
    trigger.last.as_ref().expect("a firing").outcome.clone()
}

struct Setup {
    _profile: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    gateway: Gateway,
    project: Id,
    agent: String,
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

/// A project with one staffed agent.
async fn setup() -> Setup {
    let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let gateway = Gateway::open(profile.path()).unwrap();
    let Reply::Project(project) = send(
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
    let agent = format!("a{}", &nonce()[..12]);
    let draft = AgentDraft {
        id: agent.clone(),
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
    };
    let saved = send(
        &gateway,
        Command::SaveAgent {
            draft,
            expected_digest: None,
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    let staffed = send(
        &gateway,
        Command::SetStaffing {
            staffing: staffing(&agent, project.id),
            expected: None,
        },
    )
    .await;
    assert_eq!(staffed, Reply::Ok);
    Setup {
        _profile: profile,
        _workspace: workspace,
        gateway,
        project: project.id,
        agent,
    }
}

impl Setup {
    fn draft(&self, schedule: Schedule, coalesce: bool) -> TriggerDraft {
        TriggerDraft {
            name: nonce(),
            project: self.project,
            agent: self.agent.clone(),
            source: TriggerSource::Clock { schedule },
            action: TriggerAction::OpenTicket {
                template: TicketTemplate {
                    kind: TicketKind::Task,
                    title: nonce(),
                    brief: nonce(),
                    acceptance: vec![nonce()],
                    priority: TicketPriority::High,
                    parent: None,
                    links: vec![],
                },
                coalesce,
            },
        }
    }

    fn hourly(&self) -> TriggerDraft {
        self.draft(
            Schedule::Every {
                seconds: 3600,
                anchor: None,
            },
            true,
        )
    }

    async fn add(&self, draft: TriggerDraft) -> Trigger {
        trigger(send(&self.gateway, Command::AddTrigger { draft }).await)
    }

    async fn fire(&self, id: Id) -> Trigger {
        trigger(send(&self.gateway, Command::FireTrigger { id }).await)
    }

    async fn ticket(&self, id: Id) -> TicketView {
        view(send(&self.gateway, Command::Ticket { id }).await)
    }

    async fn open_count(&self) -> usize {
        let Reply::Tickets(page) = send(
            &self.gateway,
            Command::Tickets {
                query: a206_core::tickets::TicketQuery {
                    project: self.project,
                    limit: 50,
                    ..Default::default()
                },
            },
        )
        .await
        else {
            panic!("no tickets");
        };
        page.tickets.len()
    }
}

/// TRG-070, TRG-071, TRG-073: a firing opens the template's ticket, Ready,
/// owned by the target agent and requested by the trigger.
#[tokio::test]
async fn a_firing_opens_its_ticket_for_the_target_agent() {
    let setup = setup().await;
    let draft = setup.hourly();
    let TriggerAction::OpenTicket { template, .. } = draft.action.clone() else {
        unreachable!()
    };
    let added = setup.add(draft).await;
    assert!(added.enabled);
    assert!(added.next.is_some());
    let fired = setup.fire(added.id).await;
    let FiringOutcome::Opened { ticket } = outcome(&fired) else {
        panic!("no ticket opened: {:?}", fired.last);
    };
    // Fired by hand: the schedule stays as it was.
    assert_eq!(fired.next, added.next);
    assert!(fired.last.as_ref().unwrap().by_hand);
    let view = setup.ticket(ticket).await;
    let opened = view.ticket;
    assert_eq!(opened.title, template.title);
    assert_eq!(opened.brief, template.brief);
    assert_eq!(opened.priority, template.priority);
    assert_eq!(opened.acceptance[0].text, template.acceptance[0]);
    assert_eq!(opened.status, TicketStatus::Ready);
    assert_eq!(opened.owner, Party::Agent(setup.agent.clone()));
    assert_eq!(opened.assignee, Party::Agent(setup.agent.clone()));
    assert_eq!(opened.requester, Requester::Trigger(added.id));
    // The firing is in the history saved with the ticket.
    let Reply::TriggerFirings(firings) =
        send(&setup.gateway, Command::TriggerFirings { id: added.id }).await
    else {
        panic!("no firings");
    };
    assert_eq!(firings.len(), 1);
    assert_eq!(firings[0].outcome, FiringOutcome::Opened { ticket });
}

/// TRG-072: while the ticket it opened is open, a coalescing trigger
/// comments on it; once it closed, the next firing opens another. One that
/// does not coalesce opens a ticket every time.
#[tokio::test]
async fn a_coalescing_trigger_comments_until_its_ticket_closes() {
    let setup = setup().await;
    let added = setup.add(setup.hourly()).await;
    let FiringOutcome::Opened { ticket } = outcome(&setup.fire(added.id).await) else {
        panic!("no ticket opened");
    };
    let again = setup.fire(added.id).await;
    assert_eq!(outcome(&again), FiringOutcome::Updated { ticket });
    assert_eq!(setup.open_count().await, 1);
    let shown = setup.ticket(ticket).await;
    let comment = shown
        .recent
        .iter()
        .find_map(|entry| match &entry.event {
            TicketEvent::Comment(text) => Some((entry.by.clone(), text.clone())),
            _ => None,
        })
        .expect("a comment");
    assert_eq!(
        comment,
        (Actor::Gateway, format!("{FIRED_AGAIN}{}", added.name))
    );
    // Closed, it is no longer commented on.
    let cancel = TicketChange::Status(StatusChange::Cancel { reason: nonce() });
    let closed = send(
        &setup.gateway,
        Command::ChangeTicket {
            id: ticket,
            expected_revision: Some(shown.ticket.revision),
            change: cancel,
        },
    )
    .await;
    assert_eq!(view(closed).ticket.status, TicketStatus::Cancelled);
    let FiringOutcome::Opened { ticket: second } = outcome(&setup.fire(added.id).await) else {
        panic!("no second ticket");
    };
    assert_ne!(second, ticket);
    // Without coalescing, each firing opens its own.
    let separate = setup
        .add(setup.draft(
            Schedule::Every {
                seconds: 3600,
                anchor: None,
            },
            false,
        ))
        .await;
    let first = outcome(&setup.fire(separate.id).await);
    let next = outcome(&setup.fire(separate.id).await);
    assert!(matches!(first, FiringOutcome::Opened { .. }));
    assert!(matches!(next, FiringOutcome::Opened { .. }));
    assert_ne!(first, next);
    assert_eq!(setup.open_count().await, 3);
}

/// TRG-002: a firing is checked against the target's staffing as it is
/// then, and refused with the reason, opening nothing, when it no longer
/// holds.
#[tokio::test]
async fn a_firing_the_staffing_no_longer_allows_is_refused() {
    let setup = setup().await;
    let added = setup.add(setup.hourly()).await;
    let removed = send(
        &setup.gateway,
        // The project's only staffing is its default.
        Command::RemoveStaffing {
            expected: Staffing {
                default: true,
                ..staffing(&setup.agent, setup.project)
            },
        },
    )
    .await;
    assert_eq!(removed, Reply::Ok);
    let fired = setup.fire(added.id).await;
    let FiringOutcome::Refused(report) = outcome(&fired) else {
        panic!("not refused: {:?}", fired.last);
    };
    assert_eq!(report.kind, ErrorKind::Conflict);
    assert_eq!(setup.open_count().await, 0);
    // A trigger is only added for an agent staffed on its project.
    let refused = send(
        &setup.gateway,
        Command::AddTrigger {
            draft: setup.hourly(),
        },
    )
    .await;
    assert_eq!(kind(refused), Some(ErrorKind::Conflict));
}

/// TRG-012: a time missed while the gateway did not look fires once, and
/// the firing says when it was due; a one-time trigger is then done.
#[tokio::test]
async fn a_missed_time_fires_once_and_says_how_late() {
    let setup = setup().await;
    let at = a206_runtime::provider::now() + 3600;
    let added = setup.add(setup.draft(Schedule::At { at }, true)).await;
    assert_eq!(added.next, Some(at));
    // Not due yet: nothing fires.
    assert_eq!(setup.gateway.fire_due_triggers(at - 1).unwrap(), Some(at));
    assert_eq!(setup.open_count().await, 0);
    let late = at + 7200;
    assert_eq!(setup.gateway.fire_due_triggers(late).unwrap(), None);
    assert_eq!(setup.gateway.fire_due_triggers(late + 1).unwrap(), None);
    let Reply::Triggers(page) = send(
        &setup.gateway,
        Command::Triggers {
            project: None,
            after: None,
        },
    )
    .await
    else {
        panic!("no triggers");
    };
    let fired = &page.triggers[0];
    let firing = fired.last.as_ref().unwrap();
    assert_eq!(firing.due, Some(at));
    assert_eq!(firing.late_by(), Some(7200));
    assert!(!firing.by_hand);
    assert!(matches!(firing.outcome, FiringOutcome::Opened { .. }));
    assert!(!fired.enabled);
    assert_eq!(fired.next, None);
    assert_eq!(setup.open_count().await, 1);
    // Done, it can still be renamed with its passed time unchanged.
    let mut renamed = setup.draft(Schedule::At { at }, true);
    renamed.name = nonce();
    let edited = trigger(
        send(
            &setup.gateway,
            Command::EditTrigger {
                id: fired.id,
                expected_revision: fired.revision,
                draft: renamed.clone(),
            },
        )
        .await,
    );
    assert_eq!(edited.name, renamed.name);
    assert_eq!(edited.next, None);
    // A new time that has passed is refused.
    let refused = send(
        &setup.gateway,
        Command::EditTrigger {
            id: fired.id,
            expected_revision: edited.revision,
            draft: setup.draft(
                Schedule::At {
                    at: a206_runtime::provider::now() - 60,
                },
                true,
            ),
        },
    )
    .await;
    assert_eq!(kind(refused), Some(ErrorKind::InvalidRequest));
}

/// An interval trigger fires once however many times passed, then waits
/// for its next time; a disabled one does not fire.
#[tokio::test]
async fn a_repeating_trigger_fires_once_per_look_and_not_while_disabled() {
    let setup = setup().await;
    let added = setup
        .add(setup.draft(
            Schedule::Every {
                seconds: 60,
                anchor: None,
            },
            false,
        ))
        .await;
    let first = added.next.unwrap();
    let later = first + 600;
    let next = setup.gateway.fire_due_triggers(later).unwrap().unwrap();
    assert!(next > later);
    assert_eq!(setup.open_count().await, 1);
    let disabled = trigger(
        send(
            &setup.gateway,
            Command::SetTriggerEnabled {
                id: added.id,
                enabled: false,
            },
        )
        .await,
    );
    assert_eq!(disabled.next, None);
    assert_eq!(setup.gateway.fire_due_triggers(next + 600).unwrap(), None);
    assert_eq!(setup.open_count().await, 1);
}

/// TRG-092: an edit names the revision it read; removing a trigger removes
/// its history and leaves its tickets.
#[tokio::test]
async fn edits_name_their_revision_and_removal_leaves_tickets() {
    let setup = setup().await;
    let added = setup.add(setup.hourly()).await;
    let mut draft = setup.hourly();
    draft.name = nonce();
    let stale = send(
        &setup.gateway,
        Command::EditTrigger {
            id: added.id,
            expected_revision: added.revision + 1,
            draft: draft.clone(),
        },
    )
    .await;
    assert_eq!(kind(stale), Some(ErrorKind::Conflict));
    let edited = trigger(
        send(
            &setup.gateway,
            Command::EditTrigger {
                id: added.id,
                expected_revision: added.revision,
                draft: draft.clone(),
            },
        )
        .await,
    );
    assert_eq!(edited.name, draft.name);
    assert!(edited.revision > added.revision);
    let FiringOutcome::Opened { ticket } = outcome(&setup.fire(added.id).await) else {
        panic!("no ticket");
    };
    let removed = send(&setup.gateway, Command::RemoveTrigger { id: added.id }).await;
    assert_eq!(removed, Reply::Ok);
    let gone = send(&setup.gateway, Command::TriggerFirings { id: added.id }).await;
    assert_eq!(kind(gone), Some(ErrorKind::NotFound));
    assert_eq!(setup.ticket(ticket).await.ticket.id, ticket);
}

/// TRG-001, TRG-003: bounds are checked when a trigger is saved.
#[tokio::test]
async fn triggers_are_bounded() {
    let setup = setup().await;
    let mut unnamed = setup.hourly();
    unnamed.name = " ".into();
    let refused = send(&setup.gateway, Command::AddTrigger { draft: unnamed }).await;
    assert_eq!(kind(refused), Some(ErrorKind::InvalidRequest));
    let mut untitled = setup.hourly();
    let TriggerAction::OpenTicket { template, .. } = &mut untitled.action else {
        unreachable!()
    };
    template.title = String::new();
    let refused = send(&setup.gateway, Command::AddTrigger { draft: untitled }).await;
    assert_eq!(kind(refused), Some(ErrorKind::InvalidRequest));
    let mut elsewhere = setup.hourly();
    elsewhere.project = Id::new_v4();
    let refused = send(&setup.gateway, Command::AddTrigger { draft: elsewhere }).await;
    assert_eq!(kind(refused), Some(ErrorKind::NotFound));
    for _ in 0..MAX_TRIGGERS {
        setup.add(setup.hourly()).await;
    }
    let refused = send(
        &setup.gateway,
        Command::AddTrigger {
            draft: setup.hourly(),
        },
    )
    .await;
    assert_eq!(kind(refused), Some(ErrorKind::Conflict));
}

impl Setup {
    fn on(
        &self,
        on: &[a206_core::triggers::TicketChangeKind],
        filter: a206_core::triggers::TicketFilter,
        coalesce: bool,
    ) -> TriggerDraft {
        let mut draft = self.hourly();
        draft.source = TriggerSource::TicketEvent {
            on: on.iter().copied().collect(),
            filter,
        };
        let TriggerAction::OpenTicket { coalesce: c, .. } = &mut draft.action else {
            unreachable!()
        };
        *c = coalesce;
        draft
    }

    async fn open_ticket(&self, priority: TicketPriority) -> TicketView {
        view(
            send(
                &self.gateway,
                Command::OpenTicket {
                    draft: a206_core::tickets::TicketDraft {
                        project: self.project,
                        kind: TicketKind::Task,
                        title: nonce(),
                        brief: nonce(),
                        acceptance: vec![],
                        priority,
                        owner: Party::Agent(self.agent.clone()),
                        parent: None,
                        depends_on: BTreeSet::new(),
                        links: vec![],
                        backlog: false,
                    },
                },
            )
            .await,
        )
    }

    /// Answer queued ticket changes until none fires, at most `passes` times.
    fn settle(&self, passes: usize) {
        for _ in 0..passes {
            if !self.gateway.answer_ticket_changes().unwrap() {
                return;
            }
        }
        panic!("ticket-event triggers kept firing");
    }

    async fn triggers(&self) -> Vec<Trigger> {
        let Reply::Triggers(page) = send(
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
}

/// TRG-040, TRG-070: a ticket-event trigger fires once on the changes and
/// tickets it names, opening its ticket with what changed under a heading.
#[tokio::test]
async fn a_ticket_change_fires_the_triggers_that_name_it_once() {
    use a206_core::triggers::{TicketChangeKind, TicketFilter};
    let setup = setup().await;
    let urgent = TicketFilter {
        priority: Some(TicketPriority::Urgent),
        ..TicketFilter::default()
    };
    let on_close = setup
        .add(setup.on(&[TicketChangeKind::Closed], urgent, false))
        .await;
    assert_eq!(on_close.next, None);
    // Commented, or not urgent: it does not fire.
    let low = setup.open_ticket(TicketPriority::Low).await;
    let urgent = setup.open_ticket(TicketPriority::Urgent).await;
    let comment = TicketChange::Comment(nonce());
    let commented = send(
        &setup.gateway,
        Command::ChangeTicket {
            id: urgent.ticket.id,
            expected_revision: None,
            change: comment,
        },
    )
    .await;
    assert!(matches!(commented, Reply::Ticket(_)));
    for shown in [&low, &urgent] {
        let current = setup.ticket(shown.ticket.id).await;
        let cancel = TicketChange::Status(StatusChange::Cancel { reason: nonce() });
        let closed = send(
            &setup.gateway,
            Command::ChangeTicket {
                id: shown.ticket.id,
                expected_revision: Some(current.ticket.revision),
                change: cancel,
            },
        )
        .await;
        assert!(matches!(closed, Reply::Ticket(_)));
    }
    setup.settle(4);
    // Looked at again, nothing fires twice.
    assert!(!setup.gateway.answer_ticket_changes().unwrap());
    let fired = &setup.triggers().await[0];
    let FiringOutcome::Opened { ticket } = outcome(fired) else {
        panic!("no ticket opened: {:?}", fired.last);
    };
    let Reply::TriggerFirings(firings) =
        send(&setup.gateway, Command::TriggerFirings { id: fired.id }).await
    else {
        panic!("no firings");
    };
    assert_eq!(firings.len(), 1);
    assert!(!firings[0].by_hand);
    assert!(firings[0].chain.is_empty());
    let brief = setup.ticket(ticket).await.ticket.brief;
    assert!(brief.contains("## From a ticket change"));
    assert!(brief.contains(&urgent.ticket.key));
    assert!(!brief.contains(&low.ticket.key));
}

/// TRG-041: a trigger never fires on a ticket it opened, and a chain of
/// ticket-event firings is refused at its fifth step, recording the chain.
#[tokio::test]
async fn ticket_event_triggers_cannot_loop() {
    use a206_core::triggers::{MAX_CHAIN, TicketChangeKind, TicketFilter};
    let setup = setup().await;
    // Alone, a trigger on every opened ticket does not answer its own.
    let alone = setup
        .add(setup.on(&[TicketChangeKind::Opened], TicketFilter::default(), false))
        .await;
    setup.open_ticket(TicketPriority::Normal).await;
    setup.settle(8);
    assert_eq!(setup.open_count().await, 2);
    // Nor does one on closed tickets answer the closing of one it opened.
    let on_close = setup
        .add(setup.on(&[TicketChangeKind::Closed], TicketFilter::default(), false))
        .await;
    let FiringOutcome::Opened { ticket } = outcome(&setup.fire(on_close.id).await) else {
        panic!("no ticket opened");
    };
    setup.settle(8);
    let current = setup.ticket(ticket).await;
    let cancel = TicketChange::Status(StatusChange::Cancel { reason: nonce() });
    let closed = send(
        &setup.gateway,
        Command::ChangeTicket {
            id: ticket,
            expected_revision: Some(current.ticket.revision),
            change: cancel,
        },
    )
    .await;
    assert!(matches!(closed, Reply::Ticket(_)));
    setup.settle(8);
    let Reply::TriggerFirings(firings) =
        send(&setup.gateway, Command::TriggerFirings { id: on_close.id }).await
    else {
        panic!("no firings");
    };
    assert_eq!(firings.len(), 1);
    // `alone` answered the opening of that ticket with one of its own.
    assert_eq!(setup.open_count().await, 3);
    for id in [alone.id, on_close.id] {
        let removed = send(&setup.gateway, Command::RemoveTrigger { id }).await;
        assert_eq!(removed, Reply::Ok);
    }
    // Two such triggers answer each other until the chain is long enough.
    let first = setup
        .add(setup.on(&[TicketChangeKind::Opened], TicketFilter::default(), false))
        .await;
    let second = setup
        .add(setup.on(&[TicketChangeKind::Opened], TicketFilter::default(), false))
        .await;
    setup.open_ticket(TicketPriority::Normal).await;
    setup.settle(16);
    // The three open before, the user's new ticket, then two chains of
    // four firings each.
    assert_eq!(setup.open_count().await, 4 + 2 * MAX_CHAIN);
    for id in [first.id, second.id] {
        let Reply::TriggerFirings(firings) =
            send(&setup.gateway, Command::TriggerFirings { id }).await
        else {
            panic!("no firings");
        };
        let refused = firings
            .iter()
            .find(|firing| matches!(firing.outcome, FiringOutcome::Refused(_)))
            .expect("a refused firing");
        assert_eq!(refused.chain.len(), MAX_CHAIN);
    }
}

/// TRG-041: the user's own change to a ticket a chain of firings opened
/// starts a new chain (the gateway's and agents' changes carry it on; see
/// the ticket_work unit test).
#[tokio::test]
async fn a_users_change_to_a_triggered_ticket_starts_a_new_chain() {
    use a206_core::triggers::{TicketChangeKind, TicketFilter};
    let setup = setup().await;
    let urgent = TicketFilter {
        priority: Some(TicketPriority::Urgent),
        ..TicketFilter::default()
    };
    let on_open = setup
        .add(setup.on(&[TicketChangeKind::Opened], urgent, false))
        .await;
    setup.open_ticket(TicketPriority::Urgent).await;
    setup.settle(4);
    let FiringOutcome::Opened { ticket } = outcome(&setup.triggers().await[0]) else {
        panic!("no ticket opened");
    };
    // The templates open High tickets, so only this one answers the close.
    let high = TicketFilter {
        priority: Some(TicketPriority::High),
        ..TicketFilter::default()
    };
    let on_close = setup
        .add(setup.on(&[TicketChangeKind::Closed], high, false))
        .await;
    let current = setup.ticket(ticket).await;
    let cancel = TicketChange::Status(StatusChange::Cancel { reason: nonce() });
    let closed = send(
        &setup.gateway,
        Command::ChangeTicket {
            id: ticket,
            expected_revision: Some(current.ticket.revision),
            change: cancel,
        },
    )
    .await;
    assert!(matches!(closed, Reply::Ticket(_)));
    setup.settle(4);
    let Reply::TriggerFirings(firings) =
        send(&setup.gateway, Command::TriggerFirings { id: on_close.id }).await
    else {
        panic!("no firings");
    };
    assert_eq!(firings.len(), 1);
    assert!(firings[0].chain.is_empty());
    let _ = on_open;
}

/// TRG-040: a new ticket only opens; where it starts is no status move.
#[tokio::test]
async fn a_new_tickets_first_status_is_no_move() {
    use a206_core::triggers::{TicketChangeKind, TicketFilter};
    let setup = setup().await;
    setup
        .add(setup.on(
            &[TicketChangeKind::StatusChanged(
                a206_core::tickets::TicketStatus::Backlog,
            )],
            TicketFilter::default(),
            false,
        ))
        .await;
    let opened = send(
        &setup.gateway,
        Command::OpenTicket {
            draft: a206_core::tickets::TicketDraft {
                project: setup.project,
                kind: TicketKind::Task,
                title: nonce(),
                brief: nonce(),
                acceptance: vec![],
                priority: TicketPriority::Normal,
                owner: Party::Agent(setup.agent.clone()),
                parent: None,
                depends_on: BTreeSet::new(),
                links: vec![],
                backlog: true,
            },
        },
    )
    .await;
    assert!(matches!(opened, Reply::Ticket(_)));
    setup.settle(4);
    assert_eq!(setup.triggers().await[0].last, None);
    assert_eq!(setup.open_count().await, 1);
}

/// TRG-040: a trigger answers only changes made after it was added or
/// enabled as it is.
#[tokio::test]
async fn a_trigger_answers_only_changes_made_while_it_was_on() {
    use a206_core::triggers::{TicketChangeKind, TicketFilter};
    let setup = setup().await;
    let shown = setup.open_ticket(TicketPriority::Normal).await;
    let comment = || async {
        let commented = send(
            &setup.gateway,
            Command::ChangeTicket {
                id: shown.ticket.id,
                expected_revision: None,
                change: TicketChange::Comment(nonce()),
            },
        )
        .await;
        assert!(matches!(commented, Reply::Ticket(_)));
    };
    // Only the user's Normal ticket: the triggers' own tickets are High.
    let normal = TicketFilter {
        priority: Some(TicketPriority::Normal),
        ..TicketFilter::default()
    };
    let on_comment = || setup.on(&[TicketChangeKind::Commented], normal.clone(), true);
    // Queued before it was added.
    comment().await;
    let added = setup.add(on_comment()).await;
    // Queued while it was disabled.
    let disabled = setup.add(on_comment()).await;
    let off = send(
        &setup.gateway,
        Command::SetTriggerEnabled {
            id: disabled.id,
            enabled: false,
        },
    )
    .await;
    assert!(matches!(off, Reply::Trigger(_)));
    comment().await;
    let on = send(
        &setup.gateway,
        Command::SetTriggerEnabled {
            id: disabled.id,
            enabled: true,
        },
    )
    .await;
    assert!(matches!(on, Reply::Trigger(_)));
    setup.settle(4);
    let last = |id| {
        let setup = &setup;
        async move {
            setup
                .triggers()
                .await
                .into_iter()
                .find(|t| t.id == id)
                .unwrap()
                .last
        }
    };
    assert_eq!(last(disabled.id).await, None);
    // The added trigger answers the second comment only.
    let Reply::TriggerFirings(firings) =
        send(&setup.gateway, Command::TriggerFirings { id: added.id }).await
    else {
        panic!("no firings");
    };
    assert_eq!(firings.len(), 1);
    // Both answer what comes after.
    comment().await;
    setup.settle(4);
    assert!(last(disabled.id).await.is_some());
}

/// A ticket-event trigger's brief leaves room for the change it reports, so
/// a brief at its limit still opens a ticket.
#[tokio::test]
async fn a_ticket_event_brief_at_its_limit_still_opens_a_ticket() {
    use a206_core::triggers::{TicketChangeKind, TicketFilter};
    let setup = setup().await;
    let with_brief = |len: usize| {
        let mut draft = setup.on(&[TicketChangeKind::Opened], TicketFilter::default(), false);
        let TriggerAction::OpenTicket { template, .. } = &mut draft.action else {
            unreachable!()
        };
        template.brief = "b".repeat(len);
        draft
    };
    let refused = send(
        &setup.gateway,
        Command::AddTrigger {
            draft: with_brief(a206_core::tickets::MAX_BRIEF),
        },
    )
    .await;
    assert_eq!(kind(refused), Some(ErrorKind::InvalidRequest));
    let added = setup
        .add(with_brief(a206_core::tickets::MAX_BRIEF - 1024))
        .await;
    setup.open_ticket(TicketPriority::Normal).await;
    setup.settle(4);
    let fired = setup.triggers().await;
    let fired = fired.iter().find(|t| t.id == added.id).unwrap();
    assert!(
        matches!(outcome(fired), FiringOutcome::Opened { .. }),
        "{:?}",
        fired.last
    );
}

/// TRG-013: many triggers due at one moment fire a few at a time, the rest
/// a moment later, so their runs do not all start at once.
#[tokio::test]
async fn many_triggers_due_at_once_are_spread_over_passes() {
    use a206_runtime::gateway::{FIRE_BURST, FIRE_SPREAD};
    let setup = setup().await;
    let at = a206_runtime::provider::now() + 3600;
    let extra = 2;
    for _ in 0..FIRE_BURST + extra {
        setup.add(setup.draft(Schedule::At { at }, false)).await;
    }
    let again = at + FIRE_SPREAD;
    assert_eq!(setup.gateway.fire_due_triggers(at).unwrap(), Some(again));
    assert_eq!(setup.open_count().await, FIRE_BURST);
    // Nothing more fires before the spread has passed.
    assert_eq!(
        setup.gateway.fire_due_triggers(again - 1).unwrap(),
        Some(again)
    );
    assert_eq!(setup.open_count().await, FIRE_BURST);
    assert_eq!(setup.gateway.fire_due_triggers(again).unwrap(), None);
    assert_eq!(setup.open_count().await, FIRE_BURST + extra);
}

/// TRG-013 with TRG-012: a recurring trigger that waited its turn in a
/// spread fires its waiting time, and a time that came due meanwhile still
/// fires later instead of being skipped.
#[tokio::test]
async fn a_trigger_waiting_in_a_spread_keeps_its_later_times() {
    use a206_runtime::gateway::{FIRE_BURST, FIRE_SPREAD};
    let setup = setup().await;
    let every_second = || Schedule::Cron {
        expression: "* * * * * *".into(),
        zone: Some("UTC".into()),
    };
    let mut ids = Vec::new();
    for _ in 0..=FIRE_BURST {
        ids.push(setup.add(setup.draft(every_second(), false)).await.id);
    }
    let nexts = async || -> Vec<(Id, Option<u64>)> {
        let Reply::Triggers(page) = send(
            &setup.gateway,
            Command::Triggers {
                project: None,
                after: None,
            },
        )
        .await
        else {
            panic!("no triggers");
        };
        page.triggers.iter().map(|t| (t.id, t.next)).collect()
    };
    let first = nexts().await.iter().filter_map(|(_, n)| *n).max().unwrap();
    // Every trigger is due at `first`; one waits its turn.
    assert_eq!(
        setup.gateway.fire_due_triggers(first).unwrap(),
        Some(first + FIRE_SPREAD)
    );
    let waiting: Vec<Id> = nexts()
        .await
        .into_iter()
        .filter(|(_, next)| next.is_some_and(|next| next <= first))
        .map(|(id, _)| id)
        .collect();
    assert_eq!(waiting.len(), 1);
    // It fires in the next pass, and its next time is the one that came
    // due while it waited, not one after the pass.
    setup
        .gateway
        .fire_due_triggers(first + FIRE_SPREAD)
        .unwrap();
    let next = nexts()
        .await
        .into_iter()
        .find(|(id, _)| *id == waiting[0])
        .unwrap()
        .1;
    // Due at `first` or a second before, the times after it that came due
    // during the spread are still ahead of it.
    assert!(next.is_some_and(|next| next <= first + 1), "{next:?}");
}
