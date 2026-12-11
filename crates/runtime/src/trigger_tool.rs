//! Agent-added triggers (docs/spec/triggers.md, "Agent-added triggers"): a
//! [`ToolHost`] that lets an agent add, list and remove triggers that target
//! itself, with clock or ticket-event sources only (TRG-060 – TRG-062).
//!
//! The tools are offered only in an agent's conversation and its helpers.
//! Each `trigger_add` waits for the user's approval of that exact call,
//! even where the tool is allowed: the host's own permission is `Ask`, and
//! the gateway never applies anything less. The gateway checks the rest
//! when the call is made: the agent holds the conversation, enabled and
//! staffed; it adds for itself, within the 16 triggers it may hold; it
//! removes only triggers it added.
use crate::{
    gateway::{AgentAction, TriggerDesk},
    schedule_tool::{allow, optional, preview, schedule, text},
    tools::{ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope, ToolSpec},
};
use a206_core::{
    ErrorKind, ErrorReport, Id, Schedule, ToolPermission,
    tickets::{Party, TicketPriority, TicketStatus},
    triggers::{
        FiringOutcome, MAX_AGENT_TRIGGERS, TicketChangeKind, TicketFilter, Trigger, TriggerAction,
        TriggerAuthor, TriggerSource,
    },
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Adds a trigger for the calling agent.
pub const ADD: &str = "trigger_add";
/// Lists the triggers that target the calling agent in its project.
pub const LIST: &str = "trigger_list";
/// Removes a trigger the calling agent added.
pub const REMOVE: &str = "trigger_remove";
/// Longest message or brief a result shows.
pub const TEXT_BYTES: usize = 512;
/// Most bytes of triggers one `trigger_list` returns; `next_after` goes on.
pub const LIST_BYTES: usize = 48 * 1024;

/// Why a trigger tool call failed.
#[derive(Debug, thiserror::Error)]
pub enum TriggerToolError {
    #[error("trigger tools work only in an agent's conversation")]
    NoAgent,
    #[error("unknown trigger tool `{0}`")]
    UnknownTool(String),
    #[error("give either a clock (`at`, `every_seconds` or `cron`) or `on`, not both")]
    Source,
    #[error("give exactly one of `message` and `ticket_title`")]
    Action,
    #[error("`{0}` goes with `ticket_title` only")]
    TicketOnly(&'static str),
    #[error("`only_mine` goes with `on` only")]
    OnOnly,
    #[error("`on` lists at least one change")]
    NoChange,
    #[error("`{0}` has the wrong type")]
    Type(&'static str),
    #[error("`on` names an unknown change `{0}`: use opened, closed, commented or status:NAME")]
    Change(String),
    #[error("`priority` must be one of low, normal, high or urgent")]
    Priority,
    #[error("`{0}` is not a trigger ID")]
    Id(&'static str, #[source] uuid::Error),
}
impl crate::error::Classified for TriggerToolError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::UnknownTool(_) => ErrorKind::NotFound,
            Self::NoAgent => ErrorKind::PermissionDenied,
            _ => ErrorKind::InvalidRequest,
        })
    }
}
fn fail(error: TriggerToolError) -> ErrorReport {
    crate::error::report(&error)
}

/// Offers the trigger tools to agents.
pub struct TriggerHost {
    desk: TriggerDesk,
}
impl TriggerHost {
    pub fn new(desk: TriggerDesk) -> Self {
        Self { desk }
    }

    pub fn specs() -> Vec<ToolSpec> {
        let spec = |name: &str, description: &str, parameters: Value, permission| ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
            capabilities: BTreeSet::new(),
            permission,
            // A listing is one JSON value bounded below the output cap, and
            // useless cut. Adding and removing commit before they return, so
            // their small results are never turned into a failure for lack
            // of room.
            whole_output: name == LIST,
            side_effects: name != LIST,
            waits_for_user: false,
        };
        let statuses: Vec<String> = TicketStatus::ALL
            .iter()
            .map(|status| format!("status:{}", status.name()))
            .collect();
        vec![
            spec(
                ADD,
                &format!(
                    "Add a trigger for yourself in this project. It fires on a clock (give exactly one of `at`, `every_seconds` or `cron`) or when a ticket of the project changes (`on`). When it fires it either sends `message` into this conversation, where you run on it, or opens a ticket for you titled `ticket_title` (commenting on that ticket instead while it is still open). You may hold {MAX_AGENT_TRIGGERS} triggers you added. The user approves each call."
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "A short name the user will see."},
                        "at": {"type": "string", "description": "Once, at this RFC 3339 time with an offset, such as 2030-01-02T09:00:00Z."},
                        "every_seconds": {"type": "integer", "minimum": 60, "description": "Repeat this many seconds apart, starting now."},
                        "cron": {"type": "string", "description": "A cron expression: five fields, or six with seconds first."},
                        "zone": {"type": "string", "description": "The IANA time zone for `cron`; the gateway's own zone if omitted."},
                        "on": {"type": "array", "minItems": 1, "items": {"type": "string", "description": format!("opened, closed, commented, or a move to a status: {}", statuses.join(", "))}, "description": "Fire when a ticket of this project changes in one of these ways. Your own trigger's changes never fire it."},
                        "only_mine": {"type": "boolean", "description": "With `on`: only tickets assigned to you."},
                        "message": {"type": "string", "description": "Send this into this conversation when it fires; include everything you will need then."},
                        "ticket_title": {"type": "string", "description": "Open a ticket for you with this title when it fires."},
                        "ticket_brief": {"type": "string", "description": "The opened ticket's brief; what the source reports is added below it."},
                        "priority": {"enum": ["low", "normal", "high", "urgent"], "description": "The opened ticket's priority; normal if omitted."}
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
                ToolPermission::Ask,
            ),
            spec(
                LIST,
                "List the triggers that target you in this project, whoever added them, oldest first. Only those you added can be removed here. A long listing stops early with `next_after`; call again with `after` set to it.",
                json!({
                    "type": "object",
                    "properties": {
                        "after": {"type": "string", "description": "`next_after` from the previous listing."}
                    },
                    "additionalProperties": false
                }),
                ToolPermission::Allow,
            ),
            spec(
                REMOVE,
                "Remove a trigger you added. Triggers the user added cannot be removed here.",
                json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "description": "The ID trigger_add or trigger_list returned."}
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
                ToolPermission::Allow,
            ),
        ]
    }

    fn run(&self, scope: &ToolScope, request: &ToolRequest) -> Result<Value, ErrorReport> {
        let agent = scope
            .agent
            .as_deref()
            .ok_or_else(|| fail(TriggerToolError::NoAgent))?;
        let args = &request.arguments;
        match request.name.as_str() {
            ADD => {
                allow(
                    args,
                    &[
                        "name",
                        "at",
                        "every_seconds",
                        "cron",
                        "zone",
                        "on",
                        "only_mine",
                        "message",
                        "ticket_title",
                        "ticket_brief",
                        "priority",
                    ],
                )?;
                let name = text(args, "name")?;
                let source = source(args, agent)?;
                let action = action(args)?;
                let trigger = self
                    .desk
                    .add(scope.thread, agent, name, source, action)
                    .map_err(|error| crate::error::report(&error))?;
                Ok(describe(&trigger, agent))
            }
            LIST => {
                allow(args, &["after"])?;
                let after = match optional(args, "after") {
                    None => None,
                    Some(after) => Some(cursor(
                        after
                            .as_str()
                            .ok_or_else(|| fail(TriggerToolError::Type("after")))?,
                    )?),
                };
                let triggers = self
                    .desk
                    .list(scope.thread, agent)
                    .map_err(|error| crate::error::report(&error))?;
                let mut listed = Vec::new();
                let mut last = None;
                let mut bytes = 0;
                let mut remaining = triggers
                    .iter()
                    .filter(|t| after.is_none_or(|after| (t.created, t.id) > after))
                    .peekable();
                while let Some(trigger) = remaining.peek() {
                    let entry = describe(trigger, agent);
                    bytes += entry.to_string().len() + 1;
                    if bytes > LIST_BYTES {
                        break;
                    }
                    listed.push(entry);
                    last = Some((trigger.created, trigger.id));
                    remaining.next();
                }
                let more = remaining.peek().is_some();
                let mine = TriggerAuthor::Agent(agent.to_owned());
                Ok(json!({
                    "total": triggers.len(),
                    "next_after": last
                        .filter(|_| more)
                        .map(|(created, id)| format!("{created}:{id}")),
                    "triggers": listed,
                    "you_may_add": MAX_AGENT_TRIGGERS
                        .saturating_sub(triggers.iter().filter(|t| t.author == mine).count()),
                }))
            }
            REMOVE => {
                allow(args, &["id"])?;
                let id: Id = text(args, "id")?
                    .parse()
                    .map_err(|e| fail(TriggerToolError::Id("id", e)))?;
                self.desk
                    .remove(scope.thread, agent, id)
                    .map_err(|error| crate::error::report(&error))?;
                Ok(json!({ "removed": id }))
            }
            other => Err(fail(TriggerToolError::UnknownTool(other.into()))),
        }
    }
}

/// The position a `next_after` names.
fn cursor(text: &str) -> Result<(u64, Id), ErrorReport> {
    let bad = |e| fail(TriggerToolError::Id("after", e));
    let (created, id) = text
        .split_once(':')
        .ok_or_else(|| fail(TriggerToolError::Type("after")))?;
    Ok((
        created
            .parse()
            .map_err(|_| fail(TriggerToolError::Type("after")))?,
        id.parse().map_err(bad)?,
    ))
}

/// The source the arguments describe: a clock, or ticket changes.
fn source(args: &Map<String, Value>, agent: &str) -> Result<TriggerSource, ErrorReport> {
    let clock = ["at", "every_seconds", "cron", "zone"]
        .iter()
        .any(|name| optional(args, name).is_some());
    match optional(args, "on") {
        None => {
            if optional(args, "only_mine").is_some() {
                return Err(fail(TriggerToolError::OnOnly));
            }
            Ok(TriggerSource::Clock {
                schedule: schedule(args)?,
            })
        }
        Some(_) if clock => Err(fail(TriggerToolError::Source)),
        Some(on) => {
            let on = on
                .as_array()
                .ok_or_else(|| fail(TriggerToolError::Type("on")))?
                .iter()
                .map(|change| {
                    change
                        .as_str()
                        .ok_or_else(|| fail(TriggerToolError::Type("on")))
                        .and_then(change_kind)
                })
                .collect::<Result<BTreeSet<_>, _>>()?;
            if on.is_empty() {
                return Err(fail(TriggerToolError::NoChange));
            }
            let mine = match optional(args, "only_mine") {
                None => false,
                Some(mine) => mine
                    .as_bool()
                    .ok_or_else(|| fail(TriggerToolError::Type("only_mine")))?,
            };
            Ok(TriggerSource::TicketEvent {
                on,
                filter: TicketFilter {
                    assignee: mine.then(|| Party::Agent(agent.to_owned())),
                    ..TicketFilter::default()
                },
            })
        }
    }
}

fn change_kind(name: &str) -> Result<TicketChangeKind, ErrorReport> {
    Ok(match name {
        "opened" => TicketChangeKind::Opened,
        "closed" => TicketChangeKind::Closed,
        "commented" => TicketChangeKind::Commented,
        other => {
            let status = other
                .strip_prefix("status:")
                .and_then(|status| TicketStatus::ALL.into_iter().find(|s| s.name() == status))
                .ok_or_else(|| fail(TriggerToolError::Change(other.to_owned())))?;
            TicketChangeKind::StatusChanged(status)
        }
    })
}

/// The action the arguments describe.
fn action(args: &Map<String, Value>) -> Result<AgentAction, ErrorReport> {
    match (optional(args, "message"), optional(args, "ticket_title")) {
        (Some(_), None) => {
            for only in ["ticket_brief", "priority"] {
                if optional(args, only).is_some() {
                    return Err(fail(TriggerToolError::TicketOnly(only)));
                }
            }
            Ok(AgentAction::Message(text(args, "message")?))
        }
        (None, Some(_)) => {
            let priority = match optional(args, "priority") {
                None => TicketPriority::Normal,
                Some(priority) => priority
                    .as_str()
                    .and_then(|p| TicketPriority::ALL.into_iter().find(|t| t.name() == p))
                    .ok_or_else(|| fail(TriggerToolError::Priority))?,
            };
            let brief = match optional(args, "ticket_brief") {
                None => String::new(),
                Some(_) => text(args, "ticket_brief")?,
            };
            Ok(AgentAction::Ticket {
                title: text(args, "ticket_title")?,
                brief,
                priority,
            })
        }
        _ => Err(fail(TriggerToolError::Action)),
    }
}

/// A trigger as the model sees it, with times in RFC 3339 and texts cut to
/// [`TEXT_BYTES`], so a result always fits the tool output cap.
fn describe(trigger: &Trigger, agent: &str) -> Value {
    let time = |seconds: u64| {
        i64::try_from(seconds)
            .ok()
            .and_then(|s| jiff::Timestamp::from_second(s).ok())
            .map(|t| t.to_string())
    };
    let when = |schedule: &Schedule| match schedule {
        Schedule::At { at } => json!({ "at": time(*at) }),
        Schedule::In { seconds } => json!({ "in_seconds": seconds }),
        Schedule::Every { seconds, .. } => json!({ "every_seconds": seconds }),
        Schedule::Cron { expression, zone } => json!({ "cron": expression, "zone": zone }),
    };
    let source = match &trigger.source {
        TriggerSource::Clock { schedule } => when(schedule),
        TriggerSource::Heartbeat { schedule } => json!({ "heartbeat": when(schedule) }),
        TriggerSource::ExtensionCheck {
            schedule,
            extension,
            check,
            ..
        } => json!({
            "extension_check": {
                "extension": preview(extension, TEXT_BYTES),
                "check": preview(check, TEXT_BYTES),
                "when": when(schedule),
            }
        }),
        TriggerSource::TicketEvent { on, filter } => {
            let on: Vec<String> = on
                .iter()
                .map(|change| match change {
                    TicketChangeKind::Opened => "opened".to_owned(),
                    TicketChangeKind::Closed => "closed".to_owned(),
                    TicketChangeKind::Commented => "commented".to_owned(),
                    TicketChangeKind::StatusChanged(status) => format!("status:{}", status.name()),
                })
                .collect();
            json!({ "on": on, "filtered": *filter != TicketFilter::default() })
        }
    };
    let action = match &trigger.action {
        TriggerAction::SendMessage { text, .. } => json!({
            "message": preview(text, TEXT_BYTES),
            "message_bytes": text.len(),
        }),
        TriggerAction::OpenTicket { template, .. } => json!({
            "ticket_title": preview(&template.title, TEXT_BYTES),
            "ticket_brief": preview(&template.brief, TEXT_BYTES),
            "priority": template.priority.name(),
        }),
    };
    let last = trigger.last.as_ref().map(|firing| {
        let outcome = match &firing.outcome {
            FiringOutcome::Running => json!("running"),
            FiringOutcome::Quiet => json!("quiet"),
            FiringOutcome::Opened { ticket } => json!({ "opened": ticket }),
            FiringOutcome::Updated { ticket } => json!({ "updated": ticket }),
            FiringOutcome::Complete => json!("complete"),
            FiringOutcome::Failed(report) => json!({ "failed": report.message }),
            FiringOutcome::Cancelled => json!("cancelled"),
            FiringOutcome::Refused(report) => json!({ "refused": report.message }),
            FiringOutcome::Unrecorded => json!("unrecorded"),
        };
        json!({ "at": time(firing.at), "outcome": outcome })
    });
    json!({
        "id": trigger.id,
        "name": preview(&trigger.name, TEXT_BYTES),
        "source": source,
        "action": action,
        "enabled": trigger.enabled,
        "next": trigger.next.and_then(time),
        "last": last,
        "added_by": if trigger.author == TriggerAuthor::Agent(agent.to_owned()) { "you" } else { "user" },
    })
}

impl ToolHost for TriggerHost {
    fn list<'a>(&'a self, scope: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async move {
            ToolListing {
                tools: if scope.agent.is_some() {
                    Self::specs()
                } else {
                    vec![]
                },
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
            self.run(scope, &request).map(|value| ToolOutput {
                text: value.to_string(),
                is_error: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// TRG-060: a source is a clock or ticket changes, never both; ticket
    /// changes name known kinds, and `only_mine` filters to the caller.
    #[test]
    fn a_source_is_one_clock_or_ticket_changes() {
        let agent = Id::new_v4().to_string();
        let both = args(json!({"every_seconds": 3600, "on": ["opened"]}));
        assert!(source(&both, &agent).is_err());
        let none = args(json!({}));
        assert!(source(&none, &agent).is_err());
        let mine_on_clock = args(json!({"every_seconds": 3600, "only_mine": true}));
        assert!(source(&mine_on_clock, &agent).is_err());
        assert!(source(&args(json!({"on": []})), &agent).is_err());
        let unknown = Id::new_v4().to_string();
        assert!(source(&args(json!({"on": [unknown]})), &agent).is_err());
        let status = TicketStatus::ALL[0];
        let changes = args(json!({
            "on": ["opened", "closed", "commented", format!("status:{}", status.name())],
            "only_mine": true
        }));
        let TriggerSource::TicketEvent { on, filter } = source(&changes, &agent).unwrap() else {
            panic!("not ticket changes");
        };
        assert_eq!(
            on,
            [
                TicketChangeKind::Opened,
                TicketChangeKind::Closed,
                TicketChangeKind::Commented,
                TicketChangeKind::StatusChanged(status),
            ]
            .into()
        );
        assert_eq!(filter.assignee, Some(Party::Agent(agent)));
        let clock = source(
            &args(json!({"every_seconds": 3600})),
            &Id::new_v4().to_string(),
        );
        assert!(matches!(clock, Ok(TriggerSource::Clock { .. })));
    }

    /// An action is a message or a ticket, never both, and ticket fields
    /// go with a ticket only.
    #[test]
    fn an_action_is_one_message_or_one_ticket() {
        let text = Id::new_v4().to_string();
        assert!(action(&args(json!({"message": text, "ticket_title": text}))).is_err());
        assert!(action(&args(json!({}))).is_err());
        assert!(action(&args(json!({"message": text, "priority": "high"}))).is_err());
        assert!(action(&args(json!({"ticket_title": text, "priority": text}))).is_err());
        assert!(matches!(
            action(&args(json!({"message": text}))),
            Ok(AgentAction::Message(message)) if message == text
        ));
        let priority = TicketPriority::ALL[TicketPriority::ALL.len() - 1];
        let Ok(AgentAction::Ticket {
            title,
            brief,
            priority: chosen,
        }) = action(&args(
            json!({"ticket_title": text, "priority": priority.name()}),
        ))
        else {
            panic!("not a ticket");
        };
        assert_eq!((title, brief, chosen), (text, String::new(), priority));
    }
}
