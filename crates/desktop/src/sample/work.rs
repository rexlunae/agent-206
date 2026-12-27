//! The sample's work: helpers, a schedule, goals, work items and tickets,
//! and what the gateway answers about them.
use super::{MINUTE, id, message, thread_in};
use a206_core::browse::{FolderEntry, FolderListing};
use a206_core::schedule::Delivery;
use a206_core::tickets::{
    Actor, AgentQueue, Arrival, Criterion, CriterionCheck, LastHeld, Link, MAX_PAGE, Party,
    Requester, Ticket, TicketEntry, TicketEvent, TicketHistory, TicketKind, TicketPage,
    TicketPriority, TicketQuery, TicketStatus, TicketSummary, TicketTrail, TicketView, WaitingOn,
    WaitingTicket,
};
use a206_core::watchers::{WatchEvent, WatchScope, Watcher, WatcherPost};
use a206_core::{
    ActivityPage, Capability, Command, Event, EventKind, Function, Goal, GoalStatus, HelperReport,
    Id, Job, JobKind, JobOutcome, JobRun, Mode, Project, Reply, Role, RunState, Schedule, Snapshot,
    Staffing, Thread, ToolBudget, WorkAssignee, WorkItem, WorkPriority, WorkStatus,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const HOUR: u64 = 60 * MINUTE;

/// The project's coordinator, and the helpers `lead` started: one at work
/// and one paused.
pub fn crew(project: &Project, lead: &Thread, now: u64) -> Vec<Thread> {
    let mut coordinator = thread_in("Coordinate agent-206", RunState::Idle, now - 5 * HOUR);
    coordinator.id = project.manager;
    coordinator.mode = Mode::Manage;
    coordinator.grant.capabilities = Mode::Manage.ceiling();
    let helper = |title: &str, status: &str, progress, number| {
        let mut helper = Thread::new(title.to_owned(), Mode::Code);
        helper.parent = Some(lead.id);
        helper.project = Some(project.id);
        helper.state = RunState::Running;
        helper.grant.capabilities = BTreeSet::from([
            Capability::ReadWorkspace,
            Capability::WriteWorkspace,
            Capability::Execute,
        ]);
        helper
            .messages
            .push(message(Role::User, title, now - 6 * MINUTE));
        helper.report = Some(Box::new(HelperReport {
            status: status.to_owned(),
            detail: None,
            progress,
            at: now - 2 * MINUTE,
            number,
        }));
        helper
    };
    let busy = helper(
        "Check every theme's contrast",
        "Forest and Candy pass; Helix is next",
        Some(60),
        3,
    );
    let mut paused = helper(
        "Write the settings tests",
        "Waiting for the form helpers",
        None,
        1,
    );
    paused.paused = true;
    coordinator.project = Some(project.id);
    let mut triage = helper("Triage new issues", "Sorted 12, 3 need you", Some(100), 2);
    triage.parent = Some(coordinator.id);
    triage.state = RunState::Complete;
    vec![coordinator, busy, paused, triage]
}

pub fn job(thread: Id, now: u64) -> Job {
    let mut last = JobRun::start(now - 30);
    last.outcome = JobOutcome::Running;
    Job {
        id: id(),
        name: "Morning summary".to_owned(),
        thread,
        text: "Summarize what changed since yesterday.".to_owned(),
        kind: JobKind::Message,
        schedule: Schedule::Every {
            seconds: 24 * HOUR,
            anchor: None,
        },
        enabled: true,
        created: now - 72 * HOUR,
        next: Some(now + 24 * HOUR),
        last: Some(last),
        author: Default::default(),
        history: 0,
        deliver_to: None,
        cursor: None,
    }
}

pub fn staffing(project: &Project) -> Vec<Staffing> {
    [
        ("rae", Function::Code, true),
        ("ivo", Function::Code, false),
    ]
    .into_iter()
    .map(|(agent, function, default)| Staffing {
        agent: agent.to_owned(),
        project: project.id,
        capabilities: function
            .ceiling()
            .into_iter()
            .filter(|capability| capability.toward_project())
            .collect(),
        tool_permissions: BTreeMap::new(),
        budget: ToolBudget::default(),
        daily_tokens: None,
        default,
    })
    .collect()
}

pub fn goals(project: &Project) -> Vec<Goal> {
    let goal = |parent, title: &str, outcome: &str, status| Goal {
        id: id(),
        project: project.id,
        parent,
        title: title.to_owned(),
        outcome: outcome.to_owned(),
        status,
        revision: 1,
    };
    let desktop = goal(
        None,
        "A desktop app that feels native",
        "Every page works in the new window, and nobody needs the old one.",
        GoalStatus::Active,
    );
    let themes = goal(
        Some(desktop.id),
        "Every theme is readable",
        "Text passes contrast in all designs, light and dark.",
        GoalStatus::Active,
    );
    let phones = goal(
        None,
        "Work from a phone",
        "The web client is comfortable at 390 pixels.",
        GoalStatus::Paused,
    );
    vec![desktop, themes, phones]
}

/// Work items for `goals`, one in each open status.
pub fn items(project: &Project, goals: &[Goal]) -> Vec<WorkItem> {
    let item = |goal: usize, title: &str, status, priority, assignee| WorkItem {
        id: id(),
        project: project.id,
        parent: None,
        goal: goals.get(goal).map(|goal| goal.id),
        title: title.to_owned(),
        description: String::new(),
        status,
        priority,
        assignee,
        requested_capabilities: BTreeSet::new(),
        blocked_reason: None,
        thread: None,
        brief_admitted: false,
        run_state: None,
        run_error: None,
        revision: 1,
    };
    let reviewer = || Some(WorkAssignee::Profile("reviewer".to_owned()));
    let release = || Some(WorkAssignee::Team("release".to_owned()));
    let mut running = item(
        0,
        "Port the settings pages",
        WorkStatus::InProgress,
        WorkPriority::High,
        release(),
    );
    running.brief_admitted = true;
    running.run_state = Some(RunState::Running);
    let mut blocked = item(
        2,
        "Shrink the conversation list",
        WorkStatus::Blocked,
        WorkPriority::Normal,
        reviewer(),
    );
    blocked.blocked_reason = Some("Needs the new drawer first".to_owned());
    vec![
        item(
            0,
            "Remember the window's size",
            WorkStatus::Backlog,
            WorkPriority::Low,
            None,
        ),
        item(
            1,
            "Measure contrast in every design",
            WorkStatus::Todo,
            WorkPriority::Urgent,
            reviewer(),
        ),
        running,
        blocked,
        item(
            0,
            "Show the gateway's status in the rail",
            WorkStatus::Done,
            WorkPriority::Normal,
            reviewer(),
        ),
    ]
}

/// A ticket and its history, oldest entry first.
type Told = (Ticket, u64, Vec<TicketEntry>);

fn tickets(project: Id, conversation: Id, now: u64) -> Vec<Told> {
    let agent = |id: &str| Party::Agent(id.to_owned());
    let ticket = |number: u64, title: &str, status, priority, assignee: Party, age: u64| {
        let since = now - age;
        let opened = TicketEntry {
            seq: 1,
            at: since,
            by: Actor::User,
            event: TicketEvent::Opened,
        };
        let held = TicketEntry {
            seq: 2,
            at: since,
            by: Actor::User,
            event: TicketEvent::Held {
                to: assignee.clone(),
                how: Arrival::Opened,
                note: None,
            },
        };
        let ticket = Ticket {
            id: id(),
            key: format!("A206-{number}"),
            project,
            kind: TicketKind::Task,
            title: title.to_owned(),
            brief: String::new(),
            acceptance: Vec::new(),
            status,
            waiting: None,
            priority,
            owner: assignee.clone(),
            assignee,
            requester: Requester::User,
            parent: None,
            depends_on: BTreeSet::new(),
            links: Vec::new(),
            conversations: BTreeMap::new(),
            last_held: None,
            opened_at: since,
            status_since: since,
            revision: 3,
            next_criterion: 1,
        };
        (ticket, number, vec![opened, held])
    };
    use TicketPriority::{High, Low, Normal, Urgent};
    use TicketStatus::{Active, Backlog, Done, Ready, Review, Waiting};
    let mut review = ticket(
        7,
        "Show tickets as a board",
        Review,
        High,
        agent("rae"),
        26 * HOUR,
    );
    review.0.brief =
        "People drag tickets on paper; let them drag here too.\n\n- One lane per **status**\n- One lane per *person* on the other view"
            .to_owned();
    review.0.acceptance = vec![
        Criterion {
            id: 1,
            text: "A ticket dropped on a person is theirs".to_owned(),
            check: Some(CriterionCheck {
                evidence: "Tried with both agents".to_owned(),
                by: Actor::Agent("rae".to_owned()),
                at: now - 3 * HOUR,
            }),
        },
        Criterion {
            id: 2,
            text: "Lanes that cannot take a ticket say so".to_owned(),
            check: None,
        },
    ];
    review.0.next_criterion = 3;
    review.0.links = vec![Link::Commit("3f1c2ab".to_owned())];
    review
        .0
        .conversations
        .insert("rae".to_owned(), conversation);
    review.0.assignee = Party::User;
    review.0.status_since = now - 2 * HOUR;
    review.0.last_held = Some(LastHeld {
        from: Some(agent("rae")),
        to: Party::User,
        how: Arrival::SentForReview,
        at: now - 2 * HOUR,
    });
    review.2.extend([
        TicketEntry {
            seq: 3,
            at: now - 25 * HOUR,
            by: Actor::Agent("rae".to_owned()),
            event: TicketEvent::Comment("Starting with the lanes, then the dragging.".to_owned()),
        },
        TicketEntry {
            seq: 4,
            at: now - 3 * HOUR,
            by: Actor::Agent("rae".to_owned()),
            event: TicketEvent::Checked {
                id: 1,
                evidence: "Tried with both agents".to_owned(),
            },
        },
        TicketEntry {
            seq: 5,
            at: now - 2 * HOUR,
            by: Actor::Agent("rae".to_owned()),
            event: TicketEvent::Held {
                to: Party::User,
                how: Arrival::SentForReview,
                note: Some("Both views work. Have a look at the empty lanes.".to_owned()),
            },
        },
    ]);
    let mut asked = ticket(
        5,
        "Sign the installer",
        Waiting,
        Urgent,
        agent("ivo"),
        8 * HOUR,
    );
    asked.0.waiting = Some(WaitingOn::User);
    asked.0.assignee = Party::User;
    asked.0.status_since = now - HOUR;
    asked.0.last_held = Some(LastHeld {
        from: Some(agent("ivo")),
        to: Party::User,
        how: Arrival::AskedUser,
        at: now - HOUR,
    });
    asked.2.push(TicketEntry {
        seq: 3,
        at: now - HOUR,
        by: Actor::Agent("ivo".to_owned()),
        event: TicketEvent::Held {
            to: Party::User,
            how: Arrival::AskedUser,
            note: Some("Which certificate should I sign it with?".to_owned()),
        },
    });
    let active = ticket(
        4,
        "Port the settings pages",
        Active,
        High,
        agent("rae"),
        3 * HOUR,
    );
    let mut later = ticket(
        8,
        "Announce the release",
        Waiting,
        Normal,
        agent("rae"),
        HOUR,
    );
    later.0.waiting = Some(WaitingOn::Tickets(BTreeSet::from([asked.0.id])));
    later.0.depends_on = BTreeSet::from([asked.0.id]);
    vec![
        later,
        review,
        ticket(
            6,
            "Collect screenshots for the docs",
            Ready,
            Normal,
            agent("ivo"),
            50 * MINUTE,
        ),
        asked,
        active,
        ticket(
            3,
            "Try a compact ticket card",
            Backlog,
            Low,
            Party::User,
            70 * HOUR,
        ),
        ticket(2, "Pick the icon set", Done, Normal, Party::User, 90 * HOUR),
    ]
}

/// What the agent `id` holds of `tickets`.
fn queue(id: &str, tickets: &[Told]) -> AgentQueue {
    let party = Party::Agent(id.to_owned());
    let in_status = |status, owned: bool| -> Vec<TicketSummary> {
        tickets
            .iter()
            .filter(|(ticket, _, _)| {
                let by = if owned {
                    &ticket.owner
                } else {
                    &ticket.assignee
                };
                ticket.status == status && *by == party
            })
            .map(|(ticket, number, _)| TicketSummary::of(ticket, *number))
            .collect()
    };
    let active = in_status(TicketStatus::Active, false);
    AgentQueue {
        agent: id.to_owned(),
        max_active: 2,
        active_count: active.len() as u32,
        active,
        ready: in_status(TicketStatus::Ready, false),
        waiting: in_status(TicketStatus::Waiting, true)
            .into_iter()
            .map(|ticket| WaitingTicket {
                on: Some(WaitingOn::User),
                blocked: None,
                ticket,
            })
            .collect(),
        in_review: in_status(TicketStatus::Review, true),
        reviewing: Vec::new(),
        recently_closed: in_status(TicketStatus::Done, true),
    }
}

/// A folder tree to browse: home, and a few folders in it.
fn folder(path: Option<&Path>) -> FolderListing {
    let home = PathBuf::from("/home/me");
    let path = path.unwrap_or(&home).to_owned();
    let names: &[&str] = match path.to_str() {
        Some("/home/me") => &[".config", "Documents", "src"],
        Some("/home/me/src") => &["agent-206", "garden", "website"],
        _ => &[],
    };
    FolderListing {
        parent: path.parent().map(Path::to_owned),
        home: Some(home),
        entries: names
            .iter()
            .map(|name| FolderEntry {
                name: (*name).to_owned(),
                hidden: name.starts_with('.'),
            })
            .collect(),
        truncated: false,
        path,
    }
}

fn events(snapshot: &Snapshot, now: u64) -> Vec<Event> {
    let thread = |n: usize| snapshot.threads[n].id;
    let project = snapshot.projects[0].id;
    let mut kinds = vec![
        EventKind::ProjectChanged { id: project },
        EventKind::RunEnded {
            thread: thread(2),
            state: RunState::Complete,
        },
        EventKind::ThreadCreated { id: thread(0) },
        EventKind::SettingsChanged,
        EventKind::RunEnded {
            thread: thread(6),
            state: RunState::Failed,
        },
        EventKind::JobChanged {
            id: snapshot.jobs[0].id,
        },
    ];
    // Enough for a second page.
    kinds.extend(
        snapshot
            .threads
            .iter()
            .cycle()
            .take(a206_core::MAX_ACTIVITY as usize)
            .map(|thread| EventKind::ThreadCreated { id: thread.id }),
    );
    let total = kinds.len() as u64;
    (0u64..)
        .zip(kinds)
        .map(|(n, kind)| Event {
            sequence: total - n,
            at: now - n * 7 * MINUTE,
            kind,
        })
        .collect()
}

/// What the gateway answers about `snapshot`'s first project, and one of its
/// tickets.
/// The tickets the user is to act on, among those `work` tells of.
pub fn for_user(work: impl Fn(&Command) -> Option<Reply>, project: Id) -> Vec<TicketSummary> {
    let query = TicketQuery {
        project,
        limit: MAX_PAGE,
        ..TicketQuery::default()
    };
    let Some(Reply::Tickets(page)) = work(&Command::Tickets { query }) else {
        return vec![];
    };
    let mut tickets = page.tickets;
    tickets.retain(TicketSummary::is_for_user);
    tickets.sort_by_key(|ticket| std::cmp::Reverse(ticket.status_since));
    tickets
}

pub fn answers(
    snapshot: &Snapshot,
    now: u64,
) -> (Id, impl Fn(&Command) -> Option<Reply> + 'static) {
    let project = snapshot.projects[0].id;
    let tickets = tickets(project, snapshot.threads[0].id, now);
    let events = events(snapshot, now);
    let first = tickets[0].0.id;
    let watcher = Watcher {
        id: id(),
        scope: WatchScope::Project(project),
        destination: "releases".to_owned(),
        events: BTreeSet::from([WatchEvent::Closed, WatchEvent::Failed]),
        created: now - 90 * HOUR,
    };
    let answers = move |command: &Command| {
        let told = |id: &Id| tickets.iter().find(|(ticket, _, _)| ticket.id == *id);
        Some(match command {
            Command::Activity { before, limit } => {
                let mut older = events
                    .iter()
                    .filter(|event| before.is_none_or(|before| event.sequence < before));
                let page = older.by_ref().take(*limit as usize).cloned().collect();
                Reply::Activity(ActivityPage {
                    events: page,
                    more: older.next().is_some(),
                })
            }
            Command::AgentQueue { agent } => Reply::AgentQueue(Box::new(queue(agent, &tickets))),
            Command::ListFolders { path } => Reply::Folders(folder(path.as_deref())),
            Command::Tickets { query } => Reply::Tickets(TicketPage {
                tickets: tickets
                    .iter()
                    .filter(|(ticket, _, _)| {
                        ticket.project == query.project
                            && match query.statuses.is_empty() {
                                true => ticket.status.is_open(),
                                false => query.statuses.contains(&ticket.status),
                            }
                    })
                    .map(|(ticket, number, _)| TicketSummary::of(ticket, *number))
                    .collect(),
                next: None,
            }),
            Command::Ticket { id } => {
                let (ticket, _, history) = told(id)?;
                Reply::Ticket(Box::new(TicketView {
                    ticket: ticket.clone(),
                    children: BTreeMap::new(),
                    recent: history.iter().rev().cloned().collect(),
                }))
            }
            Command::Watchers => Reply::Watchers(vec![watcher.clone()]),
            Command::TicketTrail { id } => {
                let (ticket, _, history) = told(id)?;
                Reply::TicketTrail(TicketTrail::from_history(ticket, history))
            }
            Command::TicketHistory { id, .. } => {
                let (_, _, history) = told(id)?;
                Reply::TicketHistory(TicketHistory {
                    entries: history.iter().rev().cloned().collect(),
                    next: None,
                    // As if the watcher had told of the latest entry.
                    posts: history
                        .last()
                        .map(|entry| WatcherPost {
                            seq: entry.seq,
                            watcher: watcher.id,
                            destination: watcher.destination.clone(),
                            events: watcher.events.clone(),
                            delivery: Delivery::Sent { parts: 1 },
                        })
                        .into_iter()
                        .collect(),
                })
            }
            _ => return None,
        })
    };
    (first, answers)
}
