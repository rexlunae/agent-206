//! The sample's triggers, one from each source, a scheduled message that is
//! paused, and what each did before.
use super::id;
use a206_core::extension::{ParamKind, ParamSpec, TriggerSpec, Value};
use a206_core::schedule::Delivery;
use a206_core::tickets::{TicketKind, TicketPriority, TicketStatus};
use a206_core::triggers::{
    Firing, FiringOutcome, TicketChangeKind, TicketFilter, TicketTemplate, Trigger, TriggerAction,
    TriggerAuthor, TriggerPage, TriggerSource,
};
use a206_core::{
    Capability, Command, ErrorKind, ErrorReport, Id, Job, JobKind, JobOutcome, JobRun,
    PluginSummary, Project, Reply, Schedule, Snapshot,
};
use std::collections::{BTreeMap, BTreeSet};

const HOUR: u64 = 60 * 60;

/// An extension that offers a check to schedules.
pub fn plugin() -> PluginSummary {
    let param = |name: &str, kind, description: &str, required| ParamSpec {
        name: name.to_owned(),
        kind,
        description: description.to_owned(),
        required,
    };
    PluginSummary {
        id: "example.feeds".to_owned(),
        name: "Feeds".to_owned(),
        description: "Watches news feeds.".to_owned(),
        capabilities: BTreeSet::from([Capability::Web]),
        enabled: true,
        version: "sample".to_owned(),
        granted: BTreeSet::from([Capability::Web]),
        tools: vec![],
        panels: vec![],
        triggers: vec![TriggerSpec {
            name: "new_items".to_owned(),
            description: "Reports the entries a feed gained since the last check.".to_owned(),
            capabilities: BTreeSet::from([Capability::Web]),
            params: vec![
                param("address", ParamKind::String, "The feed’s address", true),
                param(
                    "most",
                    ParamKind::Integer,
                    "How many entries to report",
                    false,
                ),
                param(
                    "full_text",
                    ParamKind::Boolean,
                    "Whole entries, not titles",
                    false,
                ),
                param(
                    "hours",
                    ParamKind::Number,
                    "How old an entry may be, in hours",
                    false,
                ),
            ],
            side_effects: false,
            whole_output: false,
        }],
        hooks: vec![],
        hosts: vec![],
        source: Default::default(),
    }
}

/// A message that was scheduled into `thread` and is paused.
pub fn paused(thread: Id, now: u64) -> Job {
    let mut last = JobRun::start(now - 70 * HOUR);
    last.outcome = JobOutcome::Quiet;
    last.ended = Some(now - 70 * HOUR + 40);
    Job {
        id: id(),
        name: "Check the inbox folder".to_owned(),
        thread,
        text: String::new(),
        kind: JobKind::Heartbeat,
        schedule: Schedule::Every {
            seconds: 2 * HOUR,
            anchor: None,
        },
        enabled: false,
        created: now - 200 * HOUR,
        next: None,
        last: Some(last),
        author: Default::default(),
        history: 0,
        deliver_to: None,
        cursor: None,
    }
}

fn firing(at: u64, outcome: FiringOutcome) -> Firing {
    Firing {
        id: id(),
        at,
        due: Some(at),
        by_hand: false,
        chain: vec![],
        ended: (outcome != FiringOutcome::Running).then_some(at + 90),
        outcome,
        delivery: None,
    }
}

/// The triggers of `project`, whose `conversation` is with its agent.
fn triggers(project: &Project, conversation: Id, ticket: Id, now: u64) -> Vec<Trigger> {
    let trigger = |name: &str, agent: &str, source, action| Trigger {
        id: id(),
        name: name.to_owned(),
        project: project.id,
        agent: agent.to_owned(),
        source,
        action,
        enabled: true,
        author: TriggerAuthor::User,
        created: now - 300 * HOUR,
        next: None,
        last: None,
        opened: None,
        cursor: None,
        revision: 1,
    };
    let ticket_of =
        |title: &str, brief: &str, kind, acceptance: &[&str]| TriggerAction::OpenTicket {
            template: TicketTemplate {
                kind,
                title: title.to_owned(),
                brief: brief.to_owned(),
                acceptance: acceptance.iter().map(|&line| line.to_owned()).collect(),
                priority: TicketPriority::Normal,
                parent: None,
                links: vec![],
            },
            coalesce: true,
        };
    let message = |text: &str| TriggerAction::SendMessage {
        conversation,
        text: text.to_owned(),
        deliver_to: None,
    };
    let cron = |expression: &str, zone: Option<&str>| Schedule::Cron {
        expression: expression.to_owned(),
        zone: zone.map(str::to_owned),
    };

    let mut nightly = trigger(
        "Nightly triage",
        "rae",
        TriggerSource::Clock {
            schedule: cron("30 2 * * *", Some("Europe/Berlin")),
        },
        ticket_of(
            "Triage yesterday’s reports",
            "Read what came in, sort out duplicates and rank the rest.",
            TicketKind::Task,
            &["Every report has a priority"],
        ),
    );
    if let TriggerAction::OpenTicket { template, .. } = &mut nightly.action {
        template.parent = Some(ticket);
    }
    nightly.next = Some(now + 5 * HOUR);
    nightly.last = Some(firing(now - 19 * HOUR, FiringOutcome::Opened { ticket }));
    nightly.opened = Some(ticket);

    let mut feeds = trigger(
        "New releases of gpui",
        "ivo",
        TriggerSource::ExtensionCheck {
            schedule: Schedule::Every {
                seconds: 6 * HOUR,
                anchor: None,
            },
            extension: plugin().id,
            check: "new_items".to_owned(),
            args: vec![
                (
                    "address".to_owned(),
                    Value::Str("https://example.org/feed".to_owned()),
                ),
                ("full_text".to_owned(), Value::Bool(false)),
                ("hours".to_owned(), Value::Int(36)),
            ]
            .into_iter()
            .collect(),
        },
        ticket_of(
            "Look at the new gpui release",
            "Say what changes for the desktop app.",
            TicketKind::Task,
            &[],
        ),
    );
    feeds.next = Some(now + 2 * HOUR);
    feeds.author = TriggerAuthor::Agent("ivo".to_owned());
    feeds.last = Some(firing(now - 4 * HOUR, FiringOutcome::Quiet));

    let mut heartbeat = trigger(
        "Heartbeat",
        "rae",
        TriggerSource::Heartbeat {
            schedule: cron("0 9 * * 1-5", None),
        },
        message(""),
    );
    heartbeat.next = Some(now + 14 * HOUR);
    heartbeat.last = Some(firing(now - 10 * HOUR, FiringOutcome::Complete));

    let blocked = trigger(
        "Help with waiting tickets",
        "rae",
        TriggerSource::TicketEvent {
            on: BTreeSet::from([TicketChangeKind::StatusChanged(TicketStatus::Waiting)]),
            filter: TicketFilter {
                priority: Some(TicketPriority::Urgent),
                ..TicketFilter::default()
            },
        },
        message("Find out what this ticket waits for, and whether you can clear it."),
    );

    let mut once = trigger(
        "Freeze for the release",
        "rae",
        TriggerSource::Clock {
            schedule: Schedule::At {
                at: now - 30 * HOUR,
            },
        },
        message("From now on, only fixes go in."),
    );
    once.enabled = false;
    once.last = Some(firing(now - 30 * HOUR, FiringOutcome::Complete));
    vec![nightly, feeds, heartbeat, blocked, once]
}

/// What `trigger` did, newest first.
fn firings(trigger: &Trigger, now: u64) -> Vec<Firing> {
    let Some(last) = trigger.last.clone() else {
        return vec![];
    };
    let mut late = firing(now - 43 * HOUR, FiringOutcome::Complete);
    late.due = Some(now - 44 * HOUR);
    late.delivery = Some(Delivery::Sent { parts: 1 });
    let mut by_hand = firing(now - 50 * HOUR, FiringOutcome::Cancelled);
    by_hand.by_hand = true;
    by_hand.due = None;
    let refused = firing(
        now - 60 * HOUR,
        FiringOutcome::Refused(ErrorReport::new(
            ErrorKind::PermissionDenied,
            "The agent is disabled",
        )),
    );
    vec![last, late, by_hand, refused]
}

/// What the gateway answers about its schedules, one of which opened
/// `ticket`.
pub fn answers(
    snapshot: &Snapshot,
    ticket: Id,
    now: u64,
) -> impl Fn(&Command) -> Option<Reply> + 'static {
    let talks = snapshot
        .threads
        .iter()
        .find(|thread| thread.agent.is_some() && thread.project == Some(snapshot.projects[0].id));
    let conversation = talks.map_or(snapshot.threads[0].id, |thread| thread.id);
    let triggers = triggers(&snapshot.projects[0], conversation, ticket, now);
    let runs: BTreeMap<Id, Vec<JobRun>> = snapshot
        .jobs
        .iter()
        .map(|job| (job.id, job.last.iter().cloned().collect()))
        .collect();
    move |command| {
        Some(match command {
            Command::Triggers { project, .. } => Reply::Triggers(TriggerPage {
                triggers: triggers
                    .iter()
                    .filter(|trigger| project.is_none_or(|project| project == trigger.project))
                    .cloned()
                    .collect(),
                next: None,
            }),
            Command::TriggerFirings { id } => {
                let trigger = triggers.iter().find(|trigger| trigger.id == *id)?;
                Reply::TriggerFirings(firings(trigger, now))
            }
            Command::JobRuns { id } => Reply::JobRuns(runs.get(id)?.clone()),
            _ => return None,
        })
    }
}
