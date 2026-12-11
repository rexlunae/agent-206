//! `agent206 trigger`: rules that open a ticket for an agent when their
//! source fires, over the same gateway commands every client uses
//! (TRG-092). Output is TOML.
use crate::tickets_cli::PriorityArg;
use a206_core::{
    Command, Reply,
    schedule::Delivery,
    tickets::{Party, TicketStatus},
    tickets::{TicketKind, TicketPriority},
    triggers::{
        Firing, FiringOutcome, TicketChangeKind, TicketFilter, TicketTemplate, Trigger,
        TriggerAction, TriggerDraft, TriggerSource,
    },
};
use a206_runtime::client::Client;
use anyhow::{Result, bail};
use clap::Subcommand;
use serde::Serialize;
use uuid::Uuid;

#[derive(Subcommand)]
pub enum TriggerCommand {
    /// List triggers with their next and latest firings.
    List {
        /// Only this project's triggers.
        #[arg(long)]
        project: Option<Uuid>,
    },
    /// Add a trigger that opens a ticket for an agent, or messages one of
    /// its conversations, on a clock or when a ticket of the project
    /// changes. Give exactly one of --at, --in, --every, --cron or --on;
    /// with a clock, --heartbeat or --check reads something first and acts
    /// only on what it reports.
    Add(Box<TriggerArgs>),
    /// Replace a trigger's definition, naming the revision you read.
    Edit {
        id: Uuid,
        #[arg(long)]
        revision: u64,
        #[command(flatten)]
        definition: Box<TriggerArgs>,
    },
    /// Let a trigger fire again, from now; times passed meanwhile are skipped.
    Enable { id: Uuid },
    /// Stop a trigger from firing until it is enabled.
    Disable { id: Uuid },
    /// Fire a trigger now, leaving its schedule as it is.
    Fire { id: Uuid },
    /// List a trigger's latest firings, newest first.
    Firings { id: Uuid },
    /// Remove a trigger and its history. Tickets it opened stay.
    Remove { id: Uuid },
}

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("what").required(true).multiple(false)))]
pub struct TriggerArgs {
    /// The project whose agent the trigger serves.
    project: Uuid,
    /// The target agent, staffed on the project.
    agent: String,
    /// A short name for the trigger.
    #[arg(long)]
    name: String,
    /// The title of each ticket it opens. Give this or --conversation.
    #[arg(long, group = "what")]
    title: Option<String>,
    /// Instead of opening tickets, send a message into this conversation,
    /// one of the agent's in the project, as if typed there.
    #[arg(long, group = "what")]
    conversation: Option<Uuid>,
    /// With --conversation: the message. A heartbeat or check sends what
    /// it reports after it, and may leave it out.
    #[arg(long, requires = "conversation")]
    message: Option<String>,
    /// With --conversation: also post each run's reply to this messenger
    /// destination (a webhook, or name/chat).
    #[arg(long, requires = "conversation")]
    deliver_to: Option<String>,
    /// On its clock, read HEARTBEAT.md at the project root and act on its
    /// checklist; an empty one fires quiet, as does a reply of exactly
    /// HEARTBEAT_OK.
    #[arg(long, conflicts_with_all = ["check", "on"])]
    heartbeat: bool,
    /// On its clock, ask an extension's trigger, as EXTENSION/TRIGGER (see
    /// `extension list`), whether it fired, and act on its report.
    #[arg(long, value_parser = crate::schedule_cli::trigger, conflicts_with = "on")]
    check: Option<(String, String)>,
    /// With --check: its arguments as TOML, e.g. --args 'url = "https://example.org/"'.
    #[arg(long, requires = "check", default_value = "")]
    args: String,
    #[arg(long, default_value = "")]
    brief: String,
    /// Open goal tickets, whose children carry the work.
    #[arg(long)]
    goal: bool,
    /// An acceptance criterion; repeat for more.
    #[arg(long)]
    criterion: Vec<String>,
    #[arg(long, value_enum, default_value = "normal")]
    priority: PriorityArg,
    #[arg(long)]
    parent: Option<Uuid>,
    /// `work-item=ID`, `pull-request=URL`, `commit=SHA` or `url=URL`; repeat for more.
    #[arg(long)]
    link: Vec<String>,
    /// Open a new ticket at every firing, rather than commenting on the
    /// one it opened last while that is still open.
    #[arg(long)]
    no_coalesce: bool,
    /// Once, at an RFC 3339 time such as 2026-10-18T09:00:00Z.
    #[arg(long, group = "when")]
    at: Option<String>,
    /// Once, after this long (for example "90m" or "1d"), by the gateway's clock.
    #[arg(long = "in", group = "when")]
    after: Option<String>,
    /// Repeatedly, at this interval (for example "90m" or "1d").
    #[arg(long, group = "when")]
    every: Option<String>,
    /// Start the --every grid at this RFC 3339 time instead of when the
    /// gateway accepts the trigger.
    #[arg(long, requires = "every")]
    anchor: Option<String>,
    /// On a cron expression: five fields, or six with seconds first.
    #[arg(long, group = "when")]
    cron: Option<String>,
    /// The IANA time zone of --cron, when not the gateway's own.
    #[arg(long, requires = "cron")]
    zone: Option<String>,
    /// When a ticket of the project changes: `opened`, `closed`,
    /// `commented`, or `status=STATUS` (backlog, ready, active, waiting,
    /// review, done, cancelled); repeat for more.
    #[arg(long, group = "when")]
    on: Vec<String>,
    /// With --on, only tickets assigned to `user` or this agent.
    #[arg(long, requires = "on")]
    if_assignee: Option<String>,
    /// With --on, only tickets owned by `user` or this agent.
    #[arg(long, requires = "on")]
    if_owner: Option<String>,
    /// With --on, only tickets of this priority.
    #[arg(long, value_enum, requires = "on")]
    if_priority: Option<PriorityArg>,
    /// With --on, only children of this ticket.
    #[arg(long, requires = "on")]
    if_parent: Option<Uuid>,
    /// With --on, only tickets carrying a link to exactly this target.
    #[arg(long, requires = "on")]
    if_link: Option<String>,
}

/// A way a ticket changes, as `--on` names it.
fn change_kind(text: &str) -> Result<TicketChangeKind> {
    Ok(match text {
        "opened" => TicketChangeKind::Opened,
        "closed" => TicketChangeKind::Closed,
        "commented" => TicketChangeKind::Commented,
        _ => {
            let Some(status) = text.strip_prefix("status=") else {
                bail!("--on is opened, closed, commented or status=STATUS");
            };
            let status = match status {
                "backlog" => TicketStatus::Backlog,
                "ready" => TicketStatus::Ready,
                "active" => TicketStatus::Active,
                "waiting" => TicketStatus::Waiting,
                "review" => TicketStatus::Review,
                "done" => TicketStatus::Done,
                "cancelled" => TicketStatus::Cancelled,
                _ => {
                    bail!("a status is backlog, ready, active, waiting, review, done or cancelled")
                }
            };
            TicketChangeKind::StatusChanged(status)
        }
    })
}

/// `user` is the user; `agent:ID` names an agent, also one whose id is
/// `user`; any other text is an agent's id.
fn party(text: String) -> Party {
    if text == "user" {
        Party::User
    } else if let Some(agent) = text.strip_prefix("agent:") {
        Party::Agent(agent.to_owned())
    } else {
        Party::Agent(text)
    }
}

fn draft(args: TriggerArgs) -> Result<TriggerDraft> {
    let source = if args.on.is_empty() {
        let schedule = crate::schedule_cli::schedule(
            args.at,
            args.after,
            args.every,
            args.anchor,
            args.cron,
            args.zone,
        )?;
        match args.check {
            Some((extension, check)) => TriggerSource::ExtensionCheck {
                schedule,
                extension,
                check,
                args: crate::extension_cli::toml_args(&args.args)?,
            },
            None if args.heartbeat => TriggerSource::Heartbeat { schedule },
            None => TriggerSource::Clock { schedule },
        }
    } else {
        TriggerSource::TicketEvent {
            on: args
                .on
                .iter()
                .map(|kind| change_kind(kind))
                .collect::<Result<_>>()?,
            filter: TicketFilter {
                assignee: args.if_assignee.map(party),
                owner: args.if_owner.map(party),
                kind: None,
                priority: args.if_priority.map(TicketPriority::from),
                parent: args.if_parent,
                link: args.if_link,
            },
        }
    };
    Ok(TriggerDraft {
        name: args.name,
        project: args.project,
        agent: args.agent,
        source,
        action: match args.conversation {
            Some(conversation) => TriggerAction::SendMessage {
                conversation,
                text: args.message.unwrap_or_default(),
                deliver_to: args.deliver_to,
            },
            None => TriggerAction::OpenTicket {
                template: TicketTemplate {
                    kind: if args.goal {
                        TicketKind::Goal
                    } else {
                        TicketKind::Task
                    },
                    title: args
                        .title
                        .ok_or_else(|| anyhow::anyhow!("give --title, or --conversation"))?,
                    brief: args.brief,
                    acceptance: args.criterion,
                    priority: TicketPriority::from(args.priority),
                    parent: args.parent,
                    links: args
                        .link
                        .iter()
                        .map(|link| crate::tickets_cli::link(link))
                        .collect::<Result<_>>()?,
                },
                coalesce: !args.no_coalesce,
            },
        },
    })
}

/// A firing the gateway refused fails the command, with its report, after
/// the trigger is printed.
/// The firing's refusal or failure, or its reply's failed posting, as the
/// command's error.
fn failure(firing: &Firing) -> Result<()> {
    match (&firing.outcome, &firing.delivery) {
        (FiringOutcome::Refused(report) | FiringOutcome::Failed(report), _)
        | (_, Some(Delivery::Failed(report))) => Err(report.clone().into()),
        _ => Ok(()),
    }
}

/// How often a fired trigger's history is read while its firing runs.
const POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// Firing `firing` of trigger `id` once it has ended.
async fn wait_for(client: &Client, id: Uuid, firing: Uuid) -> Result<Firing> {
    loop {
        tokio::time::sleep(POLL).await;
        let firings = match call(client, Command::TriggerFirings { id }).await? {
            Reply::TriggerFirings(firings) => firings,
            _ => bail!("gateway did not return the trigger's firings"),
        };
        match ended(firings, firing) {
            Some(Some(ended)) => return Ok(ended),
            Some(None) => {}
            None => bail!("the firing is no longer in the trigger's history"),
        }
    }
}

/// Whether `firing` is still running, or still posting its reply.
fn pending(firing: &Firing) -> bool {
    firing.outcome == FiringOutcome::Running || firing.delivery == Some(Delivery::Posting)
}

/// Firing `id` of `firings` once it has ended and its reply is posted or
/// not; `Some(None)` while it is pending; `None` once it is gone.
fn ended(firings: Vec<Firing>, id: Uuid) -> Option<Option<Firing>> {
    let firing = firings.into_iter().find(|firing| firing.id == id)?;
    Some((!pending(&firing)).then_some(firing))
}

fn print(value: &impl Serialize) -> Result<()> {
    print!("{}", toml::to_string_pretty(value)?);
    Ok(())
}

async fn call(client: &Client, command: Command) -> Result<Reply> {
    match client.call(command).await? {
        Reply::Error(report) => Err(report.into()),
        reply => Ok(reply),
    }
}

async fn one(client: &Client, command: Command) -> Result<()> {
    match call(client, command).await? {
        Reply::Trigger(trigger) => print(&*trigger),
        _ => bail!("gateway did not return the trigger"),
    }
}

pub async fn run(client: &Client, action: TriggerCommand) -> Result<()> {
    match action {
        TriggerCommand::List { project } => {
            // Pages are sized to fit one reply; the listing is all of them.
            let mut triggers: Vec<Trigger> = vec![];
            let mut after = None;
            loop {
                match call(client, Command::Triggers { project, after }).await? {
                    Reply::Triggers(page) => {
                        triggers.extend(page.triggers);
                        match page.next {
                            Some(next) if Some(next) != after => after = Some(next),
                            _ => break,
                        }
                    }
                    _ => bail!("gateway did not return its triggers"),
                }
            }
            #[derive(Serialize)]
            struct Listing {
                triggers: Vec<Trigger>,
            }
            print(&Listing { triggers })
        }
        TriggerCommand::Add(args) => {
            one(
                client,
                Command::AddTrigger {
                    draft: draft(*args)?,
                },
            )
            .await
        }
        TriggerCommand::Edit {
            id,
            revision,
            definition,
        } => {
            one(
                client,
                Command::EditTrigger {
                    id,
                    expected_revision: revision,
                    draft: draft(*definition)?,
                },
            )
            .await
        }
        TriggerCommand::Enable { id } => {
            one(client, Command::SetTriggerEnabled { id, enabled: true }).await
        }
        TriggerCommand::Disable { id } => {
            one(client, Command::SetTriggerEnabled { id, enabled: false }).await
        }
        TriggerCommand::Fire { id } => match call(client, Command::FireTrigger { id }).await? {
            Reply::Trigger(trigger) => {
                // A heartbeat, a check or a message runs on after the reply:
                // the command waits for the firing it started, then prints
                // that firing as it ended.
                match trigger.last.clone() {
                    Some(firing) if pending(&firing) => {
                        print(&*trigger)?;
                        #[derive(Serialize)]
                        struct Ended {
                            ended: Firing,
                        }
                        let ended = wait_for(client, id, firing.id).await?;
                        println!();
                        print(&Ended {
                            ended: ended.clone(),
                        })?;
                        failure(&ended)
                    }
                    Some(firing) => {
                        print(&*trigger)?;
                        failure(&firing)
                    }
                    None => print(&*trigger),
                }
            }
            _ => bail!("gateway did not return the trigger"),
        },
        TriggerCommand::Firings { id } => {
            match call(client, Command::TriggerFirings { id }).await? {
                Reply::TriggerFirings(firings) => {
                    #[derive(Serialize)]
                    struct History {
                        firings: Vec<Firing>,
                    }
                    print(&History { firings })
                }
                _ => bail!("gateway did not return the trigger's firings"),
            }
        }
        TriggerCommand::Remove { id } => match call(client, Command::RemoveTrigger { id }).await? {
            Reply::Ok => Ok(()),
            _ => bail!("gateway did not confirm the removal"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Schedule;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        action: TriggerCommand,
    }

    #[test]
    fn an_added_trigger_opens_the_ticket_it_describes_on_its_clock() {
        let project = Uuid::new_v4();
        let agent = format!("agent-{}", Uuid::new_v4().simple());
        let title = format!("title {}", Uuid::new_v4());
        let cli = Cli::try_parse_from([
            "trigger",
            "add",
            &project.to_string(),
            &agent,
            "--name",
            "nightly",
            "--title",
            &title,
            "--criterion",
            "one",
            "--criterion",
            "two",
            "--priority",
            "high",
            "--link",
            "url=https://example.org/",
            "--every",
            "1d",
            "--no-coalesce",
        ])
        .unwrap();
        let TriggerCommand::Add(args) = cli.action else {
            panic!("not an add");
        };
        let draft = draft(*args).unwrap();
        assert_eq!(draft.project, project);
        assert_eq!(draft.agent, agent);
        assert_eq!(
            draft.source,
            TriggerSource::Clock {
                schedule: Schedule::Every {
                    seconds: 86_400,
                    anchor: None
                }
            }
        );
        let TriggerAction::OpenTicket { template, coalesce } = draft.action else {
            panic!("not an open-ticket action");
        };
        assert!(!coalesce);
        assert_eq!(template.title, title);
        assert_eq!(template.acceptance, ["one", "two"]);
        assert_eq!(template.priority, TicketPriority::High);
        assert_eq!(template.kind, TicketKind::Task);
        assert_eq!(template.links.len(), 1);
    }

    #[test]
    fn a_ticket_event_trigger_names_its_changes_and_filter() {
        let project = Uuid::new_v4().to_string();
        let owner = format!("agent-{}", Uuid::new_v4().simple());
        let cli = Cli::try_parse_from([
            "trigger",
            "add",
            &project,
            "a",
            "--name",
            "n",
            "--title",
            "t",
            "--on",
            "closed",
            "--on",
            "status=review",
            "--if-owner",
            &owner,
            "--if-priority",
            "urgent",
        ])
        .unwrap();
        let TriggerCommand::Add(args) = cli.action else {
            panic!("not an add");
        };
        let TriggerSource::TicketEvent { on, filter } = draft(*args).unwrap().source else {
            panic!("not a ticket-event source");
        };
        assert_eq!(
            on.into_iter().collect::<Vec<_>>(),
            [
                TicketChangeKind::StatusChanged(TicketStatus::Review),
                TicketChangeKind::Closed
            ]
        );
        assert_eq!(filter.owner, Some(Party::Agent(owner)));
        assert_eq!(filter.priority, Some(TicketPriority::Urgent));
        assert_eq!(filter.assignee, None);
        // A clock and a ticket change cannot both fire one trigger.
        assert!(
            Cli::try_parse_from([
                "trigger", "add", &project, "a", "--name", "n", "--title", "t", "--on", "closed",
                "--every", "1h",
            ])
            .is_err()
        );
        assert!(change_kind("status=nowhere").is_err());
    }

    #[test]
    fn a_refused_or_failed_firing_fails_the_command() {
        let report = || a206_core::ErrorReport {
            kind: a206_core::ErrorKind::Conflict,
            message: "the agent is not staffed on the ticket's project".into(),
            source: None,
            correlation: None,
        };
        let firing = |outcome| Firing {
            id: Uuid::new_v4(),
            at: 1,
            due: None,
            by_hand: true,
            outcome,
            ended: Some(1),
            delivery: None,
            chain: vec![],
        };
        assert!(failure(&firing(FiringOutcome::Refused(report()))).is_err());
        assert!(failure(&firing(FiringOutcome::Failed(report()))).is_err());
        let opened = firing(FiringOutcome::Opened {
            ticket: Uuid::new_v4(),
        });
        assert!(failure(&opened).is_ok());
        assert!(failure(&firing(FiringOutcome::Complete)).is_ok());
        // A reply that was not posted fails it too.
        let unposted = Firing {
            delivery: Some(Delivery::Failed(report())),
            ..firing(FiringOutcome::Complete)
        };
        assert!(failure(&unposted).is_err());
        // A firing still running is waited for; one that ended is the
        // one judged; one gone from the history is an error.
        let running = firing(FiringOutcome::Running);
        let refused = Firing {
            outcome: FiringOutcome::Refused(report()),
            ..running.clone()
        };
        assert_eq!(ended(vec![running.clone()], running.id), Some(None));
        let done = ended(vec![opened, refused.clone()], running.id).flatten();
        assert_eq!(done, Some(refused));
        assert!(failure(&done.unwrap()).is_err());
        assert_eq!(ended(vec![], running.id), None);
        // A run that completed is still waited for while its reply posts;
        // a post that then failed fails the command.
        let posting = Firing {
            outcome: FiringOutcome::Complete,
            delivery: Some(Delivery::Posting),
            ..running.clone()
        };
        assert_eq!(ended(vec![posting.clone()], running.id), Some(None));
        let unposted = Firing {
            delivery: Some(Delivery::Failed(report())),
            ..posting
        };
        let done = ended(vec![unposted], running.id).flatten().unwrap();
        assert!(failure(&done).is_err());
    }

    #[test]
    fn a_message_trigger_names_its_conversation_and_destination() {
        let project = Uuid::new_v4().to_string();
        let conversation = Uuid::new_v4();
        let text = format!("check {}", Uuid::new_v4());
        let cli = Cli::try_parse_from([
            "trigger",
            "add",
            &project,
            "a",
            "--name",
            "n",
            "--message",
            &text,
            "--conversation",
            &conversation.to_string(),
            "--deliver-to",
            "hook",
            "--every",
            "1h",
        ])
        .unwrap();
        let TriggerCommand::Add(args) = cli.action else {
            panic!("not an add");
        };
        assert_eq!(
            draft(*args).unwrap().action,
            TriggerAction::SendMessage {
                conversation,
                text,
                deliver_to: Some("hook".into()),
            }
        );
        // A message needs its conversation, and a trigger does one thing.
        let base = [
            "trigger", "add", &project, "a", "--name", "n", "--every", "1h",
        ];
        assert!(Cli::try_parse_from([&base[..], &["--message", "m"]].concat()).is_err());
        let id = conversation.to_string();
        let both = [
            &base[..],
            &["--title", "t", "--message", "m", "--conversation", &id],
        ]
        .concat();
        assert!(Cli::try_parse_from(both).is_err());
        assert!(Cli::try_parse_from(base).is_err());
    }

    #[test]
    fn a_heartbeat_or_check_reads_on_its_clock_and_may_send_no_text() {
        use a206_core::extension::Value;
        let project = Uuid::new_v4().to_string();
        let conversation = Uuid::new_v4().to_string();
        let (extension, name, url) = (
            format!("e{}", Uuid::new_v4().simple()),
            format!("t{}", Uuid::new_v4().simple()),
            format!("https://example.org/{}", Uuid::new_v4()),
        );
        let base = [
            "trigger",
            "add",
            &project,
            "a",
            "--name",
            "n",
            "--every",
            "1h",
            "--conversation",
            &conversation,
        ];
        let parsed = |extra: &[&str]| {
            let cli = Cli::try_parse_from([&base[..], extra].concat())?;
            let TriggerCommand::Add(args) = cli.action else {
                panic!("not an add");
            };
            Ok::<_, clap::Error>(draft(*args).unwrap())
        };
        let heartbeat = parsed(&["--heartbeat"]).unwrap();
        assert!(matches!(heartbeat.source, TriggerSource::Heartbeat { .. }));
        assert_eq!(
            heartbeat.action,
            TriggerAction::SendMessage {
                conversation: conversation.parse().unwrap(),
                text: String::new(),
                deliver_to: None,
            }
        );
        let named = format!("{extension}/{name}");
        let args = format!("url = \"{url}\"");
        let check = parsed(&["--check", &named, "--args", &args]).unwrap();
        let TriggerSource::ExtensionCheck {
            extension: e,
            check: c,
            args,
            ..
        } = check.source
        else {
            panic!("not an extension check");
        };
        assert_eq!((e, c), (extension, name));
        assert_eq!(args.get("url"), Some(&Value::Str(url)));
        // One source: a check is not also a heartbeat or a ticket event.
        assert!(parsed(&["--heartbeat", "--check", &named]).is_err());
        let on = Cli::try_parse_from([
            "trigger",
            "add",
            &project,
            "a",
            "--name",
            "n",
            "--title",
            "t",
            "--on",
            "opened",
            "--heartbeat",
        ]);
        assert!(on.is_err());
    }

    #[test]
    fn a_trigger_needs_exactly_one_time() {
        let project = Uuid::new_v4().to_string();
        let base = [
            "trigger", "add", &project, "a", "--name", "n", "--title", "t",
        ];
        let none = Cli::try_parse_from(base).unwrap();
        let TriggerCommand::Add(args) = none.action else {
            panic!("not an add");
        };
        assert!(draft(*args).is_err());
        let mut both = base.to_vec();
        both.extend(["--every", "1h", "--cron", "0 * * * *"]);
        assert!(Cli::try_parse_from(both).is_err());
    }
}
