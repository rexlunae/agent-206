//! `agent206 ticket` and `agent206 agent queue`: tickets over the same gateway
//! commands every client uses (TKT-091, TKT-097). Output is TOML.
use a206_core::{
    Command, Reply,
    tickets::{
        Link, Party, StatusChange, TicketChange, TicketDraft, TicketKind, TicketPriority,
        TicketQuery, TicketStatus, TicketView, WaitingOn,
    },
};
use a206_runtime::client::Client;
use anyhow::{Result, bail};
use clap::{Subcommand, ValueEnum};
use serde::Serialize;
use uuid::Uuid;

#[derive(Debug, Subcommand)]
pub enum TicketAction {
    /// List a project's tickets, newest first; open ones unless --status says otherwise.
    List {
        project: Uuid,
        #[arg(long, value_enum)]
        status: Vec<StatusArg>,
        /// `user`, or an agent id (`agent:ID` for an agent named `user`).
        #[arg(long)]
        assignee: Option<String>,
        /// `user`, or an agent id (`agent:ID` for an agent named `user`).
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        parent: Option<Uuid>,
        #[arg(long)]
        text: Option<String>,
        /// Only tickets numbered below this: the previous page's `next`.
        #[arg(long)]
        before: Option<u64>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Show a ticket with its acceptance, links, children and latest history.
    Show { ticket: Uuid },
    /// Show a page of a ticket's history, newest first.
    History {
        ticket: Uuid,
        #[arg(long)]
        before: Option<u64>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Show everyone who has held a ticket, in order.
    Trail { ticket: Uuid },
    /// Open a ticket.
    New {
        project: Uuid,
        title: String,
        #[arg(long, default_value = "")]
        brief: String,
        /// A goal ticket: its children carry the work.
        #[arg(long)]
        goal: bool,
        /// An acceptance criterion; repeat for more.
        #[arg(long)]
        criterion: Vec<String>,
        #[arg(long, value_enum, default_value = "normal")]
        priority: PriorityArg,
        /// `user`, or an agent staffed on the project (`agent:ID` for an
        /// agent named `user`).
        #[arg(long, default_value = "user")]
        owner: String,
        #[arg(long)]
        parent: Option<Uuid>,
        #[arg(long)]
        depends_on: Vec<Uuid>,
        /// `work-item=ID`, `pull-request=URL`, `commit=SHA` or `url=URL`; repeat for more.
        #[arg(long)]
        link: Vec<String>,
        /// Open it in the Backlog rather than Ready.
        #[arg(long)]
        backlog: bool,
    },
    /// Add a comment to a ticket's history.
    Comment { ticket: Uuid, text: String },
    /// Make the user or an agent the ticket's owner and assignee.
    Assign {
        ticket: Uuid,
        /// `user`, or an agent staffed on the project (`agent:ID` for an
        /// agent named `user`).
        to: String,
    },
    /// Move a ticket to Backlog, Ready or Waiting, or reopen a closed one.
    Status {
        ticket: Uuid,
        #[arg(value_enum)]
        status: MoveArg,
        /// What it waits on outside the gateway, for `waiting-outside`.
        #[arg(long)]
        reason: Option<String>,
        /// The tickets it waits on, for `waiting-tickets`.
        #[arg(long)]
        on: Vec<Uuid>,
    },
    /// Close a ticket as Done, or Cancelled with --cancel REASON.
    Close {
        ticket: Uuid,
        #[arg(long)]
        cancel: Option<String>,
    },
    /// Check an acceptance criterion with its evidence.
    Check {
        ticket: Uuid,
        criterion: u32,
        evidence: String,
    },
    /// Add or remove an acceptance criterion.
    Criterion {
        #[command(subcommand)]
        command: CriterionAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum CriterionAction {
    Add { ticket: Uuid, text: String },
    Remove { ticket: Uuid, criterion: u32 },
}

#[derive(Debug, Subcommand)]
pub enum AgentAction {
    /// Show an agent's tickets: Active, Ready in the order it takes them,
    /// Waiting, in review and recently closed.
    Queue { agent: String },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StatusArg {
    Backlog,
    Ready,
    Active,
    Waiting,
    Review,
    Done,
    Cancelled,
}
impl From<StatusArg> for TicketStatus {
    fn from(value: StatusArg) -> Self {
        match value {
            StatusArg::Backlog => Self::Backlog,
            StatusArg::Ready => Self::Ready,
            StatusArg::Active => Self::Active,
            StatusArg::Waiting => Self::Waiting,
            StatusArg::Review => Self::Review,
            StatusArg::Done => Self::Done,
            StatusArg::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum MoveArg {
    Backlog,
    Ready,
    WaitingUser,
    WaitingOutside,
    WaitingTickets,
    Reopen,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PriorityArg {
    Low,
    Normal,
    High,
    Urgent,
}
impl From<PriorityArg> for TicketPriority {
    fn from(value: PriorityArg) -> Self {
        match value {
            PriorityArg::Low => Self::Low,
            PriorityArg::Normal => Self::Normal,
            PriorityArg::High => Self::High,
            PriorityArg::Urgent => Self::Urgent,
        }
    }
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

/// What a change prints: the ticket's key, id, status and revision.
#[derive(Serialize)]
struct Changed<'a> {
    key: &'a str,
    id: Uuid,
    status: TicketStatus,
    revision: u64,
}
impl<'a> Changed<'a> {
    fn of(view: &'a TicketView) -> Self {
        Self {
            key: &view.ticket.key,
            id: view.ticket.id,
            status: view.ticket.status,
            revision: view.ticket.revision,
        }
    }
}

pub(crate) fn link(text: &str) -> Result<Link> {
    let Some((kind, target)) = text.split_once('=') else {
        bail!("a link is KIND=TARGET, for example url=https://example.com");
    };
    let target = target.to_owned();
    Ok(match kind {
        "work-item" => Link::WorkItem(target),
        "pull-request" => Link::PullRequest(target),
        "commit" => Link::Commit(target),
        "url" => Link::Url(target),
        _ => bail!("a link kind is work-item, pull-request, commit or url"),
    })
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

async fn show(client: &Client, id: Uuid) -> Result<TicketView> {
    match call(client, Command::Ticket { id }).await? {
        Reply::Ticket(view) => Ok(*view),
        _ => bail!("gateway did not return the ticket"),
    }
}

/// Apply `change` to the revision just read and print the ticket's key and
/// new status.
async fn change(client: &Client, id: Uuid, change: TicketChange) -> Result<()> {
    let expected_revision = match change {
        TicketChange::Comment(_) => None,
        _ => Some(show(client, id).await?.ticket.revision),
    };
    match call(
        client,
        Command::ChangeTicket {
            id,
            expected_revision,
            change,
        },
    )
    .await?
    {
        Reply::Ticket(view) => print(&Changed::of(&view)),
        _ => bail!("gateway did not change the ticket"),
    }
}

pub async fn run(client: &Client, action: TicketAction) -> Result<()> {
    match action {
        TicketAction::List {
            project,
            status,
            assignee,
            owner,
            parent,
            text,
            before,
            limit,
        } => {
            let query = TicketQuery {
                project,
                statuses: status.into_iter().map(Into::into).collect(),
                assignee: assignee.map(party),
                owner: owner.map(party),
                parent,
                text,
                before,
                limit,
            };
            match call(client, Command::Tickets { query }).await? {
                Reply::Tickets(page) => print(&page),
                _ => bail!("gateway did not list tickets"),
            }
        }
        TicketAction::Show { ticket } => print(&show(client, ticket).await?),
        TicketAction::History {
            ticket,
            before,
            limit,
        } => match call(
            client,
            Command::TicketHistory {
                id: ticket,
                before,
                limit,
            },
        )
        .await?
        {
            Reply::TicketHistory(page) => print(&page),
            _ => bail!("gateway did not return the history"),
        },
        TicketAction::Trail { ticket } => {
            match call(client, Command::TicketTrail { id: ticket }).await? {
                Reply::TicketTrail(trail) => print(&trail),
                _ => bail!("gateway did not return the trail"),
            }
        }
        TicketAction::New {
            project,
            title,
            brief,
            goal,
            criterion,
            priority,
            owner,
            parent,
            depends_on,
            link: links,
            backlog,
        } => {
            let draft = TicketDraft {
                project,
                kind: if goal {
                    TicketKind::Goal
                } else {
                    TicketKind::Task
                },
                title,
                brief,
                acceptance: criterion,
                priority: priority.into(),
                owner: party(owner),
                parent,
                depends_on: depends_on.into_iter().collect(),
                links: links.iter().map(|l| link(l)).collect::<Result<_>>()?,
                backlog,
            };
            match call(client, Command::OpenTicket { draft }).await? {
                Reply::Ticket(view) => print(&Changed::of(&view)),
                _ => bail!("gateway did not open the ticket"),
            }
        }
        TicketAction::Comment { ticket, text } => {
            change(client, ticket, TicketChange::Comment(text)).await
        }
        TicketAction::Assign { ticket, to } => {
            change(client, ticket, TicketChange::Assign { to: party(to) }).await
        }
        TicketAction::Status {
            ticket,
            status,
            reason,
            on,
        } => {
            let status = match status {
                MoveArg::Backlog => StatusChange::Backlog,
                MoveArg::Ready => StatusChange::Ready,
                MoveArg::Reopen => StatusChange::Reopen,
                MoveArg::WaitingUser => StatusChange::Wait(WaitingOn::User),
                MoveArg::WaitingOutside => {
                    let Some(reason) = reason else {
                        bail!("waiting-outside needs --reason");
                    };
                    StatusChange::Wait(WaitingOn::Outside(reason))
                }
                MoveArg::WaitingTickets => {
                    if on.is_empty() {
                        bail!("waiting-tickets needs --on TICKET");
                    }
                    StatusChange::Wait(WaitingOn::Tickets(on.into_iter().collect()))
                }
            };
            change(client, ticket, TicketChange::Status(status)).await
        }
        TicketAction::Close { ticket, cancel } => {
            let status = match cancel {
                Some(reason) => StatusChange::Cancel { reason },
                None => StatusChange::Done,
            };
            change(client, ticket, TicketChange::Status(status)).await
        }
        TicketAction::Check {
            ticket,
            criterion,
            evidence,
        } => {
            change(
                client,
                ticket,
                TicketChange::Check {
                    criterion,
                    evidence,
                },
            )
            .await
        }
        TicketAction::Criterion { command } => match command {
            CriterionAction::Add { ticket, text } => {
                change(client, ticket, TicketChange::AddCriterion(text)).await
            }
            CriterionAction::Remove { ticket, criterion } => {
                change(client, ticket, TicketChange::RemoveCriterion(criterion)).await
            }
        },
    }
}

pub async fn agent(client: &Client, action: AgentAction) -> Result<()> {
    match action {
        AgentAction::Queue { agent } => match call(client, Command::AgentQueue { agent }).await? {
            Reply::AgentQueue(queue) => print(&*queue),
            _ => bail!("gateway did not return the queue"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::tickets::{
        Actor, Arrival, Requester, Ticket, TicketEntry, TicketEvent, TicketTrail,
    };
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn links_and_parties_parse_from_their_command_line_forms() {
        assert_eq!(
            link("work-item=API-012").unwrap(),
            Link::WorkItem("API-012".into())
        );
        assert!(link("api-012").is_err());
        assert!(link("issue=1").is_err());
        assert_eq!(party("user".into()), Party::User);
        assert_eq!(party("writer".into()), Party::Agent("writer".into()));
        assert_eq!(party("agent:user".into()), Party::Agent("user".into()));
    }

    /// Every shape a ticket, its history and trail take prints as TOML.
    #[test]
    fn tickets_history_and_trails_print_as_toml() {
        let ticket = Ticket {
            id: Uuid::new_v4(),
            key: "B-1".into(),
            project: Uuid::new_v4(),
            kind: TicketKind::Task,
            title: "Title".into(),
            brief: "Brief".into(),
            acceptance: vec![],
            status: TicketStatus::Waiting,
            waiting: Some(WaitingOn::Tickets(BTreeSet::from([Uuid::new_v4()]))),
            priority: TicketPriority::High,
            owner: Party::Agent("writer".into()),
            assignee: Party::User,
            requester: Requester::User,
            parent: None,
            depends_on: BTreeSet::new(),
            links: vec![Link::Url("https://example.com".into())],
            conversations: BTreeMap::new(),
            opened_at: 1,
            status_since: 2,
            revision: 3,
            next_criterion: 1,
            last_held: None,
        };
        let recent = vec![
            TicketEntry {
                seq: 2,
                at: 2,
                by: Actor::Gateway,
                event: TicketEvent::Status {
                    from: TicketStatus::Ready,
                    to: TicketStatus::Waiting,
                    waiting: Some(WaitingOn::User),
                    reason: None,
                },
            },
            TicketEntry {
                seq: 1,
                at: 1,
                by: Actor::User,
                event: TicketEvent::Held {
                    to: Party::User,
                    how: Arrival::Opened,
                    note: None,
                },
            },
        ];
        let view = TicketView {
            children: BTreeMap::from([(TicketStatus::Ready, 2)]),
            recent: recent.clone(),
            ticket: ticket.clone(),
        };
        let printed = toml::to_string_pretty(&view).unwrap();
        assert!(printed.contains("key = \"B-1\""), "{printed}");
        // A change prints TOML a script can read back.
        let changed = toml::to_string_pretty(&Changed::of(&view)).unwrap();
        let read: toml::Table = toml::from_str(&changed).unwrap();
        assert_eq!(read["key"].as_str(), Some("B-1"));
        assert_eq!(read["id"].as_str(), Some(ticket.id.to_string().as_str()));
        assert_eq!(read["status"].as_str(), Some("waiting"));
        let mut history = recent;
        history.reverse();
        toml::to_string_pretty(&TicketTrail::from_history(&ticket, &history)).unwrap();
    }
}
