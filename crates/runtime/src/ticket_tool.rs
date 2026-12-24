//! Ticket tools for agents (docs/spec/tickets.md, "Agent tools"):
//! `ticket_list`, `ticket_get`, `ticket_create`, `ticket_comment`,
//! `ticket_update`, `ticket_check`, `ticket_wait`, `ticket_handoff`,
//! `ticket_submit`, `ticket_review` and `ticket_close`. An agent opens tickets for, and hands them to, only the
//! agents its definition routes work to, the ticket's requester and the
//! user (AGT-050).
//!
//! They are offered to every agent's conversation (to a helper, by
//! default only when its delegator names them, INV-011, though the user
//! may set one on a helper within its ancestors' permissions, RUN-056),
//! need no capability (AGT-012) and are allowed unless the user sets them otherwise:
//! they change nothing beyond the project's tickets, and the gateway checks
//! each call against the agent's place on the ticket when it is made
//! (TKT-060). Their results pass through the same credential removal and
//! injection marking as every tool result (TKT-062), since ticket text may
//! come from triggers and other gateways.
use crate::{
    gateway::{DeskEdit, DeskPart, DeskQuery, DeskTicket, GatewayError, TicketDesk},
    tools::{ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope, ToolSpec},
};
use a206_core::{
    ErrorKind, ErrorReport, Id, ToolPermission, UnavailableTools,
    tickets::{
        Link, MAX_PAGE, Party, StatusChange, TicketChange, TicketPriority, TicketStatus,
        TicketView, Verdict, WaitingOn,
    },
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

pub const LIST: &str = "ticket_list";
pub const GET: &str = "ticket_get";
pub const COMMENT: &str = "ticket_comment";
pub const UPDATE: &str = "ticket_update";
pub const CHECK: &str = "ticket_check";
pub const WAIT: &str = "ticket_wait";
pub const CLOSE: &str = "ticket_close";
pub const CREATE: &str = "ticket_create";
pub const HANDOFF: &str = "ticket_handoff";
pub const SUBMIT: &str = "ticket_submit";
pub const REVIEW: &str = "ticket_review";
/// The source named when the ticket tools cannot be listed.
pub const SOURCE: &str = "tickets";
/// Tickets a list returns when the call names no limit.
const DEFAULT_PAGE: u32 = 20;

/// Why a ticket tool call was refused before the gateway saw it.
#[derive(Debug, thiserror::Error)]
pub enum TicketToolError {
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("`{0}` has the wrong type or an unknown value")]
    Type(&'static str),
    #[error("unknown argument `{0}`")]
    Unknown(String),
    #[error("unknown ticket tool `{0}`")]
    UnknownTool(String),
    #[error("ticket tools work only in an agent's conversation")]
    NoAgent,
    #[error("`{0}` needs `{1}`")]
    Needs(&'static str, &'static str),
    #[error("the update changes nothing; name a field to change")]
    Empty,
    #[error("name at most one of `criterion`, `link`, `entry`, `brief_from` and `history_before`")]
    OnePart,
}
impl crate::error::Classified for TicketToolError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::UnknownTool(_) => ErrorKind::NotFound,
            Self::NoAgent => ErrorKind::PermissionDenied,
            _ => ErrorKind::InvalidRequest,
        })
    }
}
fn fail(error: TicketToolError) -> ErrorReport {
    crate::error::report(&error)
}

/// Offers the ticket tools to agents.
pub struct TicketHost {
    desk: TicketDesk,
}
impl TicketHost {
    pub fn new(desk: TicketDesk) -> Self {
        Self { desk }
    }

    /// Whether `scope` may be offered the tools: an agent's conversation or
    /// one of its helpers.
    pub fn offered(scope: &ToolScope) -> bool {
        scope.agent.is_some()
    }

    pub fn specs() -> Vec<ToolSpec> {
        let spec = |name: &str, description: &str, parameters: Value| ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
            capabilities: BTreeSet::new(),
            permission: ToolPermission::Allow,
            // Reads are bounded by the gateway and read best cut short in
            // a nearly full conversation; a change's short answer is
            // useful only whole.
            whole_output: name != LIST && name != GET,
            // Allowed by default (docs/spec/tickets.md): a call changes only
            // the project's tickets, as far as the agent's place on each
            // allows, and the user may still set it to Ask or Deny.
            side_effects: false,
            waits_for_user: false,
        };
        let ticket = json!({"type": "string", "description": "The ticket's key, such as API-12, or its ID."});
        let revision = json!({"type": "integer", "minimum": 1, "description": "The ticket's revision as you last read it (from `ticket_get` or a previous change). A ticket changed since is refused: read it again."});
        let party = json!({"type": "string", "description": "`me`, `user`, or an agent's ID (`agent:ID` for an agent whose ID is `me` or `user`)."});
        let statuses: Vec<&str> = TicketStatus::ALL.iter().map(|s| s.name()).collect();
        let priorities: Vec<&str> = TicketPriority::ALL.iter().map(|p| p.name()).collect();
        let links_schema = json!({"type": "array", "maxItems": a206_core::tickets::MAX_LINKS, "items": {
            "type": "object",
            "properties": {
                "kind": {"enum": ["work_item", "pull_request", "commit", "url"]},
                "target": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_LINK}
            },
            "required": ["kind", "target"],
            "additionalProperties": false
        }});
        vec![
            spec(
                LIST,
                "List tickets of this conversation's project, newest first, in pages. Without `statuses`, only open tickets.",
                json!({
                    "type": "object",
                    "properties": {
                        "statuses": {"type": "array", "items": {"enum": statuses}, "description": "Only tickets in these statuses."},
                        "assignee": party,
                        "owner": party,
                        "parent": {"type": "string", "description": "Only children of this ticket, by key or ID."},
                        "text": {"type": "string", "maxLength": 256, "description": "Matched, ignoring case, against key, title and brief."},
                        "before": {"type": "integer", "minimum": 1, "description": "`next` from the previous page."},
                        "limit": {"type": "integer", "minimum": 1, "maximum": MAX_PAGE}
                    },
                    "additionalProperties": false
                }),
            ),
            spec(
                GET,
                "Read one ticket of this conversation's project: its revision, status and holders, brief, acceptance criteria with evidence, links, its children by status and its history, newest first. A line cut short says how to read it whole (`criterion`, `link` or `entry`, one at a time), a long brief how to read the rest (`brief_from`); older history is read in pages.",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "history_before": {"type": "integer", "minimum": 1, "description": "Show only history entries numbered below this, as a long ticket's read says."},
                        "criterion": {"type": "integer", "minimum": 1, "description": "Read only this criterion, whole, with its evidence."},
                        "link": {"type": "integer", "minimum": 1, "description": "Read only this link, whole, by its number in the read."},
                        "entry": {"type": "integer", "minimum": 1, "description": "Read only this history entry, whole."},
                        "brief_from": {"type": "integer", "minimum": 1, "description": "Read only the brief, from this point on, as a read cut short says."}
                    },
                    "required": ["ticket"],
                    "additionalProperties": false
                }),
            ),
            spec(
                COMMENT,
                "Add a comment to a ticket's history. Its owner, assignee and requester may comment; the agent working it hears of the comment.",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "text": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_COMMENT}
                    },
                    "required": ["ticket", "text"],
                    "additionalProperties": false
                }),
            ),
            spec(
                UPDATE,
                "Change a ticket's title, brief, priority or links, and add acceptance criteria, as one change: all of it is made or none. Only its owner or requester may. Fields left out stay as they are; `links` replaces the whole list.",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "revision": revision,
                        "title": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_TITLE},
                        "brief": {"type": "string", "maxLength": a206_core::tickets::MAX_BRIEF},
                        "priority": {"enum": priorities},
                        "links": links_schema.clone(),
                        "add_criteria": {"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_CRITERION}, "description": "Acceptance criteria to add, each checked later with evidence."}
                    },
                    "required": ["ticket", "revision"],
                    "additionalProperties": false
                }),
            ),
            spec(
                CHECK,
                "Check one acceptance criterion of a ticket you own, with the evidence: what you ran or saw, and its result.",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "revision": revision,
                        "criterion": {"type": "integer", "minimum": 1, "description": "The criterion's ID from `ticket_get`."},
                        "evidence": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_EVIDENCE}
                    },
                    "required": ["ticket", "revision", "criterion", "evidence"],
                    "additionalProperties": false
                }),
            ),
            spec(
                WAIT,
                "Move the ticket you are working on to Waiting: on the user (who then holds it; `reason` is your question for them), on other tickets of the project (it returns to Ready when they close), or on something outside (described in `reason`).",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "revision": revision,
                        "on": {"enum": ["user", "tickets", "outside"]},
                        "tickets": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": a206_core::tickets::MAX_DEPENDS_ON, "description": "For `tickets`: their keys or IDs."},
                        "reason": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_REASON, "description": "For `user`, what you need from them; for `outside`, what it waits for."}
                    },
                    "required": ["ticket", "revision", "on"],
                    "additionalProperties": false
                }),
            ),
            spec(
                CREATE,
                "Open a task ticket in this conversation's project, which you then request: for yourself, the user, or an agent your definition routes work to or names as a reviewer. It starts Ready for its owner. You may have 64 open tickets you opened, and open 32 in one run.",
                json!({
                    "type": "object",
                    "properties": {
                        "title": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_TITLE},
                        "brief": {"type": "string", "maxLength": a206_core::tickets::MAX_BRIEF, "description": "What the work is and why, for whoever takes it."},
                        "acceptance": {"type": "array", "maxItems": a206_core::tickets::MAX_CRITERIA, "items": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_CRITERION}, "description": "Criteria its owner checks with evidence before it is Done."},
                        "priority": {"enum": priorities},
                        "owner": {"type": "string", "description": "`me` (the default), `user`, or an agent's ID (`agent:ID` for an agent whose ID is `me` or `user`)."},
                        "child": {"type": "boolean", "description": "Make it a child of the ticket this conversation works."},
                        "links": links_schema
                    },
                    "required": ["title"],
                    "additionalProperties": false
                }),
            ),
            spec(
                HANDOFF,
                "Hand a ticket you own and hold, Ready or Active, to another agent with a note: it becomes the owner and starts the ticket in its own conversation, with the brief and your note. Only the agents your definition routes work to or names as reviewers, and the ticket's requester, may take it. A manager may also hand on a Ready ticket that an agent it routes work to owns and holds, to another agent it routes work to, and to no one else. After 16 handoffs and returns without the user, the next goes to the user instead.",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "revision": revision,
                        "to": {"type": "string", "minLength": 1, "description": "The agent's ID."},
                        "note": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_REASON, "description": "What the new owner needs to know: what is done, what is left."}
                    },
                    "required": ["ticket", "revision", "to", "note"],
                    "additionalProperties": false
                }),
            ),
            spec(
                SUBMIT,
                "Send the ticket you are working on for review, once its work is done and its criteria checked: it goes to your first reviewer staffed on the project, else to whoever requested it, else to the user, and comes back to you if they ask for changes.",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "revision": revision
                    },
                    "required": ["ticket", "revision"],
                    "additionalProperties": false
                }),
            ),
            spec(
                REVIEW,
                "Decide on a ticket you are reviewing: `approve` closes it as Done (every acceptance criterion needs its evidence), `request_changes` returns it to its owner with your comment.",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "revision": revision,
                        "verdict": {"enum": ["approve", "request_changes"]},
                        "comment": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_COMMENT, "description": "For `request_changes`: what to change and why."}
                    },
                    "required": ["ticket", "revision", "verdict"],
                    "additionalProperties": false
                }),
            ),
            spec(
                CLOSE,
                "Close a ticket: `done` once every acceptance criterion is checked (only its owner: a task while working it, unless your definition lists a reviewer, then use ticket_submit; a goal whenever it is open), or `cancelled` with a reason (its owner or requester).",
                json!({
                    "type": "object",
                    "properties": {
                        "ticket": ticket,
                        "revision": revision,
                        "as": {"enum": ["done", "cancelled"]},
                        "reason": {"type": "string", "minLength": 1, "maxLength": a206_core::tickets::MAX_REASON, "description": "Why it is cancelled."}
                    },
                    "required": ["ticket", "revision", "as"],
                    "additionalProperties": false
                }),
            ),
        ]
    }

    async fn run(&self, scope: &ToolScope, request: &ToolRequest) -> Result<Value, ErrorReport> {
        let allowed: &[&str] = match request.name.as_str() {
            LIST => &[
                "statuses", "assignee", "owner", "parent", "text", "before", "limit",
            ],
            GET => &[
                "ticket",
                "history_before",
                "criterion",
                "link",
                "entry",
                "brief_from",
            ],
            COMMENT => &["ticket", "text"],
            UPDATE => &[
                "ticket",
                "revision",
                "title",
                "brief",
                "priority",
                "links",
                "add_criteria",
            ],
            CHECK => &["ticket", "revision", "criterion", "evidence"],
            WAIT => &["ticket", "revision", "on", "tickets", "reason"],
            CLOSE => &["ticket", "revision", "as", "reason"],
            CREATE => &[
                "title",
                "brief",
                "acceptance",
                "priority",
                "owner",
                "child",
                "links",
            ],
            HANDOFF => &["ticket", "revision", "to", "note"],
            SUBMIT => &["ticket", "revision"],
            REVIEW => &["ticket", "revision", "verdict", "comment"],
            other => return Err(fail(TicketToolError::UnknownTool(other.to_owned()))),
        };
        let agent = scope
            .agent
            .as_deref()
            .ok_or_else(|| fail(TicketToolError::NoAgent))?;
        let args = &request.arguments;
        if let Some(key) = args.keys().find(|key| !allowed.contains(&key.as_str())) {
            return Err(fail(TicketToolError::Unknown(key.clone())));
        }
        let desk = &self.desk;
        let at = scope.thread;
        let report = |error: GatewayError| crate::error::report(&error);
        match request.name.as_str() {
            LIST => {
                let query = list_query(args, agent)?;
                Ok(Value::String(desk.list(at, agent, query).map_err(report)?))
            }
            GET => {
                let ticket = text(args, "ticket")?;
                let read = match part(args)? {
                    Some(part) => desk.read_part(at, agent, ticket, part),
                    None => desk.read(at, agent, ticket, whole(args, "history_before")?),
                };
                Ok(Value::String(read.map_err(report)?))
            }
            COMMENT => {
                let change = TicketChange::Comment(text(args, "text")?.to_owned());
                let view = desk
                    .change(at, agent, text(args, "ticket")?, None, vec![change], None)
                    .await
                    .map_err(report)?;
                Ok(changed(&view))
            }
            UPDATE => {
                let ticket = text(args, "ticket")?;
                let revision = revision(args)?;
                let edit = desk_edit(args)?;
                let criteria = match args.get("add_criteria").filter(|v| !v.is_null()) {
                    None => vec![],
                    Some(list) => {
                        strings(list).ok_or_else(|| fail(TicketToolError::Type("add_criteria")))?
                    }
                };
                if edit == DeskEdit::default() && criteria.is_empty() {
                    return Err(fail(TicketToolError::Empty));
                }
                let view = desk
                    .edit(at, agent, ticket, revision, edit, criteria)
                    .await
                    .map_err(report)?;
                Ok(changed(&view))
            }
            CHECK => {
                let criterion = whole(args, "criterion")?
                    .and_then(|c| u32::try_from(c).ok())
                    .ok_or_else(|| fail(TicketToolError::Type("criterion")))?;
                let change = TicketChange::Check {
                    criterion,
                    evidence: text(args, "evidence")?.to_owned(),
                };
                let view = desk
                    .change(
                        at,
                        agent,
                        text(args, "ticket")?,
                        Some(revision(args)?),
                        vec![change],
                        None,
                    )
                    .await
                    .map_err(report)?;
                Ok(changed(&view))
            }
            CREATE => {
                let ticket = desk_ticket(args, agent)?;
                let view = desk
                    .create(at, agent, scope.ticket, ticket)
                    .map_err(report)?;
                Ok(changed(&view))
            }
            SUBMIT | REVIEW => {
                let change = if request.name == SUBMIT {
                    TicketChange::Submit
                } else {
                    TicketChange::Review(match text(args, "verdict")? {
                        "approve" => Verdict::Approve,
                        "request_changes" => Verdict::RequestChanges(
                            args.get("comment")
                                .filter(|v| !v.is_null())
                                .ok_or_else(|| {
                                    fail(TicketToolError::Needs(
                                        "verdict: request_changes",
                                        "comment",
                                    ))
                                })?
                                .as_str()
                                .ok_or_else(|| fail(TicketToolError::Type("comment")))?
                                .to_owned(),
                        ),
                        _ => return Err(fail(TicketToolError::Type("verdict"))),
                    })
                };
                let view = desk
                    .change(
                        at,
                        agent,
                        text(args, "ticket")?,
                        Some(revision(args)?),
                        vec![change],
                        None,
                    )
                    .await
                    .map_err(report)?;
                Ok(changed(&view))
            }
            HANDOFF => {
                let to = text(args, "to")?.trim();
                let to = to.strip_prefix("agent:").unwrap_or(to);
                let change = TicketChange::HandOff {
                    to: Party::Agent(to.to_owned()),
                    note: text(args, "note")?.to_owned(),
                };
                let view = desk
                    .change(
                        at,
                        agent,
                        text(args, "ticket")?,
                        Some(revision(args)?),
                        vec![change],
                        None,
                    )
                    .await
                    .map_err(report)?;
                let mut answer = changed(&view);
                // Stopped by the loop limit (TKT-053).
                if view.ticket.assignee == Party::User {
                    answer["handed_to_user"] = Value::String(format!(
                        "the ticket was handed off or returned {} times without the user, so it went to the user instead of {to}",
                        a206_core::tickets::MAX_HANDOFFS
                    ));
                }
                Ok(answer)
            }
            WAIT => {
                let ticket = text(args, "ticket")?;
                let on = match text(args, "on")? {
                    "user" => WaitingOn::User,
                    "outside" => WaitingOn::Outside(text(args, "reason")?.to_owned()),
                    "tickets" => {
                        let keys =
                            args.get("tickets")
                                .filter(|v| !v.is_null())
                                .ok_or_else(|| {
                                    fail(TicketToolError::Needs("on: tickets", "tickets"))
                                })?;
                        let keys =
                            strings(keys).ok_or_else(|| fail(TicketToolError::Type("tickets")))?;
                        let ids = keys
                            .iter()
                            .map(|key| desk.find_ticket(at, agent, key))
                            .collect::<Result<BTreeSet<Id>, _>>()
                            .map_err(report)?;
                        WaitingOn::Tickets(ids)
                    }
                    _ => return Err(fail(TicketToolError::Type("on"))),
                };
                // The question goes with the handoff, so the user sees what
                // is asked of them where the ticket came to them.
                let note = match on {
                    WaitingOn::User => Some(
                        args.get("reason")
                            .filter(|v| !v.is_null())
                            .ok_or_else(|| fail(TicketToolError::Needs("on: user", "reason")))?
                            .as_str()
                            .ok_or_else(|| fail(TicketToolError::Type("reason")))?
                            .to_owned(),
                    ),
                    _ => None,
                };
                let view = desk
                    .change(
                        at,
                        agent,
                        ticket,
                        Some(revision(args)?),
                        vec![TicketChange::Status(StatusChange::Wait(on))],
                        note,
                    )
                    .await
                    .map_err(report)?;
                Ok(changed(&view))
            }
            _ => {
                let status = match text(args, "as")? {
                    "done" => StatusChange::Done,
                    "cancelled" => StatusChange::Cancel {
                        reason: args
                            .get("reason")
                            .filter(|v| !v.is_null())
                            .ok_or_else(|| fail(TicketToolError::Needs("as: cancelled", "reason")))?
                            .as_str()
                            .ok_or_else(|| fail(TicketToolError::Type("reason")))?
                            .to_owned(),
                    },
                    _ => return Err(fail(TicketToolError::Type("as"))),
                };
                let view = desk
                    .change(
                        at,
                        agent,
                        text(args, "ticket")?,
                        Some(revision(args)?),
                        vec![TicketChange::Status(status)],
                        None,
                    )
                    .await
                    .map_err(report)?;
                Ok(changed(&view))
            }
        }
    }
}

/// A read's text as the model reads it, not escaped into a JSON string,
/// so the gateway's bound on it holds; a change's answer as JSON.
fn output_text(value: Value) -> String {
    match value {
        Value::String(text) => text,
        other => other.to_string(),
    }
}

/// What a change answers: enough to make the next one.
fn changed(view: &TicketView) -> Value {
    let t = &view.ticket;
    json!({
        "ticket": t.key,
        "revision": t.revision,
        "status": t.status.name(),
        "assignee": party_name(&t.assignee),
        "owner": party_name(&t.owner),
    })
}

fn party_name(party: &Party) -> String {
    match party {
        Party::User => "user".to_owned(),
        Party::Agent(id) => id.clone(),
    }
}

fn party(
    args: &Map<String, Value>,
    name: &'static str,
    me: &str,
) -> Result<Option<Party>, ErrorReport> {
    let Some(value) = args.get(name).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let value = value
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| fail(TicketToolError::Type(name)))?;
    // `agent:ID` names an agent whatever its ID, even one called `me` or
    // `user`.
    Ok(Some(match value {
        "me" => Party::Agent(me.to_owned()),
        "user" => Party::User,
        agent => Party::Agent(agent.strip_prefix("agent:").unwrap_or(agent).to_owned()),
    }))
}

fn list_query(args: &Map<String, Value>, me: &str) -> Result<DeskQuery, ErrorReport> {
    let statuses = match args.get("statuses").filter(|v| !v.is_null()) {
        None => BTreeSet::new(),
        Some(list) => strings(list)
            .and_then(|names| {
                names
                    .iter()
                    .map(|name| TicketStatus::ALL.into_iter().find(|s| s.name() == name))
                    .collect::<Option<BTreeSet<_>>>()
            })
            .ok_or_else(|| fail(TicketToolError::Type("statuses")))?,
    };
    let limit = whole(args, "limit")?
        .map(|limit| {
            u32::try_from(limit)
                .ok()
                .filter(|limit| (1..=MAX_PAGE).contains(limit))
                .ok_or_else(|| fail(TicketToolError::Type("limit")))
        })
        .transpose()?
        .unwrap_or(DEFAULT_PAGE);
    let text = match args.get("text").filter(|v| !v.is_null()) {
        None => None,
        Some(text) => Some(
            text.as_str()
                .ok_or_else(|| fail(TicketToolError::Type("text")))?
                .to_owned(),
        ),
    };
    let parent = match args.get("parent").filter(|v| !v.is_null()) {
        None => None,
        Some(parent) => Some(
            parent
                .as_str()
                .ok_or_else(|| fail(TicketToolError::Type("parent")))?
                .to_owned(),
        ),
    };
    Ok(DeskQuery {
        statuses,
        assignee: party(args, "assignee", me)?,
        owner: party(args, "owner", me)?,
        parent,
        text,
        before: whole(args, "before")?,
        limit,
    })
}

fn desk_edit(args: &Map<String, Value>) -> Result<DeskEdit, ErrorReport> {
    let optional = |name: &'static str| -> Result<Option<String>, ErrorReport> {
        match args.get(name).filter(|v| !v.is_null()) {
            None => Ok(None),
            Some(value) => value
                .as_str()
                .map(|v| Some(v.to_owned()))
                .ok_or_else(|| fail(TicketToolError::Type(name))),
        }
    };
    let priority = optional("priority")?
        .map(|name| {
            TicketPriority::ALL
                .into_iter()
                .find(|p| p.name() == name)
                .ok_or_else(|| fail(TicketToolError::Type("priority")))
        })
        .transpose()?;
    let links = match args.get("links").filter(|v| !v.is_null()) {
        None => None,
        Some(list) => Some(links(list).ok_or_else(|| fail(TicketToolError::Type("links")))?),
    };
    Ok(DeskEdit {
        title: optional("title")?,
        brief: optional("brief")?,
        priority,
        links,
    })
}

fn desk_ticket(args: &Map<String, Value>, me: &str) -> Result<DeskTicket, ErrorReport> {
    let optional = |name: &'static str| -> Result<Option<&Value>, ErrorReport> {
        Ok(args.get(name).filter(|v| !v.is_null()))
    };
    let brief = match optional("brief")? {
        None => String::new(),
        Some(brief) => brief
            .as_str()
            .ok_or_else(|| fail(TicketToolError::Type("brief")))?
            .to_owned(),
    };
    let acceptance = match optional("acceptance")? {
        None => vec![],
        Some(list) => strings(list).ok_or_else(|| fail(TicketToolError::Type("acceptance")))?,
    };
    let priority = match optional("priority")? {
        None => TicketPriority::Normal,
        Some(name) => name
            .as_str()
            .and_then(|name| TicketPriority::ALL.into_iter().find(|p| p.name() == name))
            .ok_or_else(|| fail(TicketToolError::Type("priority")))?,
    };
    let child = match optional("child")? {
        None => false,
        Some(child) => child
            .as_bool()
            .ok_or_else(|| fail(TicketToolError::Type("child")))?,
    };
    let links = match optional("links")? {
        None => vec![],
        Some(list) => links(list).ok_or_else(|| fail(TicketToolError::Type("links")))?,
    };
    Ok(DeskTicket {
        title: text(args, "title")?.to_owned(),
        brief,
        acceptance,
        priority,
        owner: party(args, "owner", me)?.unwrap_or_else(|| Party::Agent(me.to_owned())),
        child,
        links,
    })
}

fn links(list: &Value) -> Option<Vec<Link>> {
    list.as_array()?
        .iter()
        .map(|link| {
            let link = link.as_object()?;
            if link.keys().any(|k| k != "kind" && k != "target") {
                return None;
            }
            let target = link.get("target")?.as_str()?.to_owned();
            Some(match link.get("kind")?.as_str()? {
                "work_item" => Link::WorkItem(target),
                "pull_request" => Link::PullRequest(target),
                "commit" => Link::Commit(target),
                "url" => Link::Url(target),
                _ => return None,
            })
        })
        .collect()
}

fn strings(list: &Value) -> Option<Vec<String>> {
    list.as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// The one part `ticket_get` names to read whole, if any.
fn part(args: &Map<String, Value>) -> Result<Option<DeskPart>, ErrorReport> {
    let criterion = whole(args, "criterion")?;
    let link = whole(args, "link")?;
    let entry = whole(args, "entry")?;
    let brief = whole(args, "brief_from")?;
    let named = [
        criterion.is_some(),
        link.is_some(),
        entry.is_some(),
        brief.is_some(),
    ];
    let with_page = whole(args, "history_before")?.is_some();
    match named.iter().filter(|n| **n).count() {
        0 => return Ok(None),
        1 if !with_page => {}
        _ => return Err(fail(TicketToolError::OnePart)),
    }
    Ok(Some(if let Some(c) = criterion {
        DeskPart::Criterion(u32::try_from(c).map_err(|_| fail(TicketToolError::Type("criterion")))?)
    } else if let Some(l) = link {
        DeskPart::Link(usize::try_from(l).map_err(|_| fail(TicketToolError::Type("link")))?)
    } else if let Some(from) = brief {
        DeskPart::Brief(
            usize::try_from(from).map_err(|_| fail(TicketToolError::Type("brief_from")))?,
        )
    } else {
        DeskPart::Entry(entry.unwrap_or_default())
    }))
}

fn revision(args: &Map<String, Value>) -> Result<u64, ErrorReport> {
    whole(args, "revision")?.ok_or_else(|| fail(TicketToolError::Missing("revision")))
}

fn text<'a>(args: &'a Map<String, Value>, name: &'static str) -> Result<&'a str, ErrorReport> {
    args.get(name)
        .filter(|value| !value.is_null())
        .ok_or_else(|| fail(TicketToolError::Missing(name)))?
        .as_str()
        .ok_or_else(|| fail(TicketToolError::Type(name)))
}

fn whole(args: &Map<String, Value>, name: &'static str) -> Result<Option<u64>, ErrorReport> {
    match args.get(name).filter(|value| !value.is_null()) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| fail(TicketToolError::Type(name))),
    }
}

impl ToolHost for TicketHost {
    fn list<'a>(&'a self, scope: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async move {
            if !Self::offered(scope) {
                return ToolListing::default();
            }
            // A helper is never offered ticket_create (RUN-055); the desk
            // refuses one anyway, should the listing be stale.
            let helper = match self.desk.is_helper(scope.thread) {
                Ok(helper) => helper,
                Err(error) => {
                    let report = crate::error::handle("list_ticket_tools", &error);
                    return ToolListing {
                        tools: vec![],
                        unavailable: vec![UnavailableTools {
                            source: SOURCE.into(),
                            error: report,
                        }],
                    };
                }
            };
            ToolListing {
                tools: Self::specs()
                    .into_iter()
                    .filter(|spec| !(helper && spec.name == CREATE))
                    .collect(),
                unavailable: vec![],
            }
        })
    }
    fn call<'a>(
        &'a self,
        scope: &'a ToolScope,
        request: ToolRequest,
    ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>> {
        Box::pin(async move {
            self.run(scope, &request).await.map(|value| ToolOutput {
                text: output_text(value),
                is_error: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn names_are_the_wire_names() {
        for status in TicketStatus::ALL {
            assert_eq!(serde_json::to_value(status).unwrap(), json!(status.name()));
        }
        for priority in TicketPriority::ALL {
            assert_eq!(
                serde_json::to_value(priority).unwrap(),
                json!(priority.name())
            );
        }
    }

    #[test]
    fn a_read_reaches_the_model_unescaped() {
        let read = "API-1 \"quoted\"\n- #3 commented: [\"a\",\"b\"]\nOlder entries: call ticket_get with history_before 3.\n";
        assert_eq!(output_text(Value::String(read.to_owned())), read);
        assert_eq!(output_text(json!({"revision": 2})), r#"{"revision":2}"#);
    }

    #[test]
    fn a_read_names_one_part_at_most() {
        assert_eq!(part(&args(json!({}))).unwrap(), None);
        assert_eq!(
            part(&args(json!({"criterion": 3}))).unwrap(),
            Some(DeskPart::Criterion(3))
        );
        assert_eq!(
            part(&args(json!({"entry": 9}))).unwrap(),
            Some(DeskPart::Entry(9))
        );
        assert_eq!(
            part(&args(json!({"brief_from": 4096}))).unwrap(),
            Some(DeskPart::Brief(4096))
        );
        for bad in [
            json!({"criterion": 1, "link": 1}),
            json!({"brief_from": 1, "entry": 1}),
            json!({"entry": 2, "history_before": 5}),
            json!({"criterion": u64::from(u32::MAX) + 1}),
        ] {
            assert!(part(&args(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_list_query_reads_statuses_parties_and_limits() {
        let query = list_query(
            &args(json!({"statuses": ["ready", "done"], "assignee": "me", "owner": "user"})),
            "coder",
        )
        .unwrap();
        assert_eq!(
            query.statuses,
            [TicketStatus::Ready, TicketStatus::Done].into()
        );
        assert_eq!(query.assignee, Some(Party::Agent("coder".into())));
        assert_eq!(query.owner, Some(Party::User));
        assert_eq!(query.limit, DEFAULT_PAGE);
        for bad in [
            json!({"statuses": ["finished"]}),
            json!({"statuses": "ready"}),
            json!({"limit": 0}),
            json!({"limit": MAX_PAGE + 1}),
            json!({"assignee": ""}),
            json!({"before": -1}),
        ] {
            assert!(list_query(&args(bad.clone()), "coder").is_err(), "{bad}");
        }
    }

    #[test]
    fn an_update_reads_only_what_it_names() {
        let edit = desk_edit(&args(json!({
            "priority": "high",
            "links": [{"kind": "pull_request", "target": "https://example.invalid/pr/1"}]
        })))
        .unwrap();
        assert_eq!(edit.title, None);
        assert_eq!(edit.priority, Some(TicketPriority::High));
        assert_eq!(
            edit.links,
            Some(vec![Link::PullRequest(
                "https://example.invalid/pr/1".into()
            )])
        );
        for bad in [
            json!({"priority": "soon"}),
            json!({"links": [{"kind": "branch", "target": "x"}]}),
            json!({"links": [{"kind": "url", "target": "x", "extra": 1}]}),
            json!({"title": 3}),
        ] {
            assert!(desk_edit(&args(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_new_ticket_is_the_callers_unless_it_names_an_owner() {
        let args = |value: Value| value.as_object().unwrap().clone();
        let mine = desk_ticket(&args(json!({"title": "t"})), "coder").unwrap();
        assert_eq!(mine.owner, Party::Agent("coder".into()));
        assert!(!mine.child);
        assert_eq!(mine.priority, TicketPriority::Normal);
        let theirs = desk_ticket(
            &args(json!({"title": "t", "owner": "user", "child": true, "acceptance": ["a"]})),
            "coder",
        )
        .unwrap();
        assert_eq!(theirs.owner, Party::User);
        assert!(theirs.child);
        assert_eq!(theirs.acceptance, vec!["a".to_owned()]);
        assert!(desk_ticket(&args(json!({"title": "t", "child": "yes"})), "coder").is_err());
        // An agent whose ID is an alias is named with `agent:`.
        let named =
            desk_ticket(&args(json!({"title": "t", "owner": "agent:user"})), "coder").unwrap();
        assert_eq!(named.owner, Party::Agent("user".into()));
        assert!(desk_ticket(&args(json!({"brief": "b"})), "coder").is_err());
    }

    #[test]
    fn the_tools_need_no_capability_and_are_offered_to_agents_only() {
        let mut scope = ToolScope {
            thread: Id::new_v4(),
            workspace: None,
            capabilities: BTreeSet::new(),
            programs: vec![],
            folders: vec![],
            folder_expiries: vec![],
            agent: None,
            ticket: None,
        };
        assert!(!TicketHost::offered(&scope));
        scope.agent = Some("coder".into());
        assert!(TicketHost::offered(&scope));
        let specs = TicketHost::specs();
        assert_eq!(specs.len(), 11);
        for spec in specs {
            assert!(spec.capabilities.is_empty(), "{}", spec.name);
            assert_eq!(spec.whole_output, spec.name != LIST && spec.name != GET);
            assert!(!spec.side_effects, "{}", spec.name);
            assert!(serde_json::to_vec(&spec.parameters).unwrap().len() < 4096);
        }
    }
}
