//! The app tools (docs/spec/app.md): what an agent may see and do of the
//! application itself.
//!
//! - `app_read` lists every page and Settings section ([`Place`]), or reads
//!   what one holds: its settings with who may change each, and for other
//!   pages what the gateway state says about them. It needs ReadHarness.
//! - `app_open` shows the user, in the conversation, a button that opens a
//!   place in their app. It changes nothing, so it needs only ReadHarness.
//! - `app_change` changes a setting that shapes only the user's own view of
//!   the app ([`Guard::Agent`]). It needs ChangeSettings, declares side
//!   effects and so asks the user until the user allows it.
//! - `app_request` asks the user for a change at a place: settings with
//!   proposed values, or in words what no setting names. It changes
//!   nothing; the client shows the request with a button that opens the
//!   place, where only the user makes the change (APP-020, AUTH-004).
use crate::{
    gateway::AppDesk,
    tools::{ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope, ToolSpec},
};
use a206_core::{
    Capability, ErrorKind, ErrorReport, EventKind, Id, RunState, Snapshot, ToolPermission,
    app::{
        self, ChangeRequest, Guard, MAX_CHANGES, MAX_DETAILS, MAX_VALUE, MAX_WHY, Opening, Place,
        Setting, SettingError, Takes,
    },
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Most conversations one read of a page lists; the newest are kept.
pub const MAX_LISTED: usize = 50;
/// Longest agent ID accepted.
const MAX_AGENT_ID: usize = 64;

/// Why an app tool call failed.
#[derive(Debug, thiserror::Error)]
pub enum AppToolError {
    #[error("unknown app tool `{0}`")]
    UnknownTool(String),
    #[error("the arguments do not fit the tool")]
    Arguments(#[source] serde_json::Error),
    #[error("unexpected argument `{0}`")]
    Unexpected(String),
    #[error("`value` is required; give null to clear a setting that may be empty")]
    NoValue,
    #[error("`{0}` is required and must be text")]
    Text(&'static str),
    #[error("unknown place `{0}`; call app_read without arguments for the list")]
    Place(String),
    #[error("{0} needs `id`: {1}")]
    NeedsId(&'static str, &'static str),
    #[error("{0} takes no `id`")]
    NoId(&'static str),
    #[error("`id` is not a {0} ID")]
    BadId(&'static str),
    #[error("no {0} has this ID")]
    NoSuch(&'static str),
    #[error("`why` must be 1 to {MAX_WHY} bytes saying why the user should look")]
    Why,
    #[error(
        "a request needs `changes` or `details`, with at most {MAX_CHANGES} changes and {MAX_DETAILS} bytes of details"
    )]
    Request,
    #[error("`{0}` is shown at {1}, not at {2}")]
    Elsewhere(&'static str, &'static str, &'static str),
    #[error("the proposed value of `{0}` is longer than {MAX_VALUE} bytes")]
    TooLong(&'static str),
    #[error("`{0}` is listed twice")]
    Twice(&'static str),
    #[error(transparent)]
    Setting(#[from] SettingError),
}
impl crate::error::Classified for AppToolError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::UnknownTool(_) | Self::NoSuch(_) => ErrorKind::NotFound,
            Self::Setting(error) => return error.kind(),
            _ => ErrorKind::InvalidRequest,
        })
    }
}
impl crate::error::Classified for SettingError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::UserOnly(_) => ErrorKind::PermissionDenied,
            Self::Unknown(_) | Self::Value { .. } | Self::NotApplied(_) => {
                ErrorKind::InvalidRequest
            }
        })
    }
}
fn fail(error: AppToolError) -> ErrorReport {
    crate::error::report(&error)
}

/// Offers the app tools to native runs.
pub struct AppHost {
    desk: AppDesk,
}
impl AppHost {
    pub fn new(desk: AppDesk) -> Self {
        Self { desk }
    }

    pub fn specs() -> Vec<ToolSpec> {
        let places: Vec<&str> = Place::ALL.iter().map(|place| place.name()).collect();
        let agent_settings: Vec<String> = Setting::ALL
            .iter()
            .filter(|setting| setting.guard() == Guard::Agent)
            .map(|setting| format!("{} ({})", setting.name(), setting.expects()))
            .collect();
        let place = json!({"enum": places, "description": "A page or Settings section; app_read without arguments describes each."});
        let id = json!({"type": "string", "description": "For `conversation`, the conversation ID; for `agent`, the agent ID; for `work` and `memory`, a project ID or nothing for all projects."});
        let why = json!({"type": "string", "description": "One or two sentences telling the user why to look."});
        let reading = BTreeSet::from([Capability::ReadHarness]);
        vec![
            ToolSpec {
                name: app::READ.into(),
                description: "Read the app the user works in. Without arguments, list every page and Settings section (`place`), what is there and which settings it shows. With `place`, read what it holds now: its settings with their values and whether you may change each, or what the gateway reports about the page. Settings hold credential names, never their values.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {"place": place, "id": id},
                    "additionalProperties": false
                }),
                capabilities: reading.clone(),
                permission: ToolPermission::Allow,
                whole_output: true,
                side_effects: false,
                waits_for_user: false,
            },
            ToolSpec {
                name: app::OPEN.into(),
                description: "Show the user, in this conversation, a button that opens a page or Settings section of their app, with why they should look. It changes nothing.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {"place": place, "id": id, "why": why},
                    "required": ["place", "why"],
                    "additionalProperties": false
                }),
                capabilities: reading.clone(),
                permission: ToolPermission::Allow,
                whole_output: false,
                side_effects: false,
                waits_for_user: false,
            },
            ToolSpec {
                name: app::CHANGE.into(),
                description: format!(
                    "Change a setting that shapes only the user's own view of the app. You may change only these: {}. Everything else (connections, messengers, MCP servers, skills, the vault, agents and their permissions, budgets, prompts) only the user changes: ask with app_request.",
                    agent_settings.join("; ")
                ),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "setting": {"type": "string", "description": "The setting's name, as app_read gives it."},
                        "value": {"description": "The new value."}
                    },
                    "required": ["setting", "value"],
                    "additionalProperties": false
                }),
                capabilities: BTreeSet::from([Capability::ChangeSettings]),
                // Side effects make it ask until the user allows it; an
                // Allow the user sets then holds (AUTH-030).
                permission: ToolPermission::Allow,
                whole_output: false,
                side_effects: true,
                waits_for_user: false,
            },
            ToolSpec {
                name: app::REQUEST.into(),
                description: "Ask the user to change something at a page or Settings section, including what only the user may change: the vault and credentials, agents, their grants, staffing and tool permissions, connections, messengers, extensions and other settings. The user sees your request in this conversation with a button that opens the place; only the user makes the change. Give `changes` for settings app_read names, with the values you propose, and `details` in words for anything else. It does not wait: read the place again later to see what the user did.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "place": place,
                        "id": id,
                        "why": why,
                        "changes": {
                            "type": "array",
                            "maxItems": MAX_CHANGES,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "setting": {"type": "string"},
                                    "value": {"description": "The value you propose."}
                                },
                                "required": ["setting", "value"],
                                "additionalProperties": false
                            }
                        },
                        "details": {"type": "string", "description": "What to change that no setting names, in words."}
                    },
                    "required": ["place", "why"],
                    "additionalProperties": false
                }),
                capabilities: reading,
                permission: ToolPermission::Allow,
                whole_output: false,
                side_effects: false,
                waits_for_user: false,
            },
        ]
    }

    /// The place `name` and `id` name, checked against the state, and for
    /// an agent against its definitions, read outside the state lock.
    /// What `place` holds beyond the snapshot: the journal for Activity
    /// and agent definitions for Agents and an agent's page (APP-003).
    fn read_beyond(
        &self,
        value: &mut Value,
        place: Place,
        id: Option<&str>,
    ) -> Result<(), ErrorReport> {
        match place {
            Place::Activity => {
                let events = self.desk.activity(MAX_LISTED, shown_to_agents)?;
                value["recent"] = Value::Array(
                    events
                        .iter()
                        .map(|event| {
                            json!({
                                "at": event.at,
                                // Events name things by ID only; no values.
                                "event": serde_json::to_value(&event.kind).unwrap_or(Value::Null),
                            })
                        })
                        .collect(),
                );
            }
            Place::Agents => {
                let agents = self.desk.agents()?;
                value["agents"] = Value::Array(
                    agents
                        .agents
                        .iter()
                        .map(|agent| {
                            json!({
                                "id": agent.id,
                                "name": agent.name,
                                "function": agent.function.label(),
                                "disabled": agent.disabled,
                            })
                        })
                        .collect(),
                );
                if !agents.problems.is_empty() {
                    value["unreadable_files"] = json!(
                        agents
                            .problems
                            .iter()
                            .map(|p| p.file.as_str())
                            .collect::<Vec<_>>()
                    );
                }
            }
            Place::Agent => {
                if let Some(id) = id {
                    value["agent"] = match self.desk.agent(id)? {
                        Ok(agent) => described(&agent),
                        Err(reasons) => json!({"id": id, "unusable_because": reasons}),
                    };
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn locate(&self, name: &str, id: Option<&str>) -> Result<(Place, Option<String>), ErrorReport> {
        let (place, id) = self.desk.read(|state| target(state, name, id))??;
        if place.takes() == Takes::Agent
            && let Some(agent) = id.as_deref()
            && !self.desk.agent_exists(agent)?
        {
            return Err(fail(AppToolError::NoSuch("agent")));
        }
        Ok((place, id))
    }

    fn run(&self, scope: &ToolScope, request: &ToolRequest) -> Result<Value, ErrorReport> {
        let args = Value::Object(request.arguments.clone());
        match request.name.as_str() {
            app::READ => {
                let place = optional_text(&request.arguments, "place")?;
                let id = optional_text(&request.arguments, "id")?;
                allow(&request.arguments, &["place", "id"])?;
                match place {
                    None if id.is_some() => Err(fail(AppToolError::Text("place"))),
                    None => Ok(places()),
                    Some(place) => {
                        let (place, id) = self.locate(&place, id.as_deref())?;
                        let mut value = self.desk.read(|state| {
                            let mut value = read(state, place, id.as_deref());
                            let mine = your_requests(state, scope.thread, place);
                            if !mine.is_empty() {
                                value["your_requests"] = Value::Array(mine);
                            }
                            value
                        })?;
                        self.read_beyond(&mut value, place, id.as_deref())?;
                        Ok(value)
                    }
                }
            }
            app::OPEN => {
                let opening: Opening =
                    serde_json::from_value(args).map_err(|e| fail(AppToolError::Arguments(e)))?;
                why(&opening.why)?;
                let (place, _) = self.locate(&opening.place, opening.id.as_deref())?;
                Ok(json!({
                    "shown": format!("The user sees a button that opens {} in their app.", place.label()),
                }))
            }
            app::CHANGE => {
                allow(&request.arguments, &["setting", "value"])?;
                let setting = Setting::parse(&required_text(&request.arguments, "setting")?)
                    .map_err(|e| fail(AppToolError::Setting(e)))?;
                // A missing value is not a request to clear (null does that).
                let value = request
                    .arguments
                    .get("value")
                    .cloned()
                    .ok_or_else(|| fail(AppToolError::NoValue))?;
                if setting.guard() != Guard::Agent {
                    return Err(fail(AppToolError::Setting(SettingError::UserOnly(setting))));
                }
                let now = self.desk.change(setting, &value)?;
                Ok(json!({"setting": setting.name(), "value": now}))
            }
            app::REQUEST => {
                let asked: ChangeRequest =
                    serde_json::from_value(args).map_err(|e| fail(AppToolError::Arguments(e)))?;
                why(&asked.why)?;
                self.locate(&asked.place, asked.id.as_deref())?;
                let place = self.desk.read(|state| check_request(state, &asked))??;
                let applies = asked.applies();
                let id = self.desk.record(scope.thread, &request.call, asked)?;
                Ok(json!({
                    "request": id,
                    "shown": format!(
                        "The user sees your request here, in their Inbox and on {}. {} Read the place again later: its `your_requests` say what they did.",
                        place.label(),
                        if applies {
                            "They can apply your values with one confirmation, change them, or turn it down."
                        } else {
                            "Only the user makes this change, on that page."
                        }
                    ),
                }))
            }
            other => Err(fail(AppToolError::UnknownTool(other.into()))),
        }
    }
}

impl ToolHost for AppHost {
    fn list<'a>(&'a self, _scope: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async move {
            ToolListing {
                tools: Self::specs(),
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

fn allow(args: &Map<String, Value>, known: &[&str]) -> Result<(), ErrorReport> {
    match args.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(fail(AppToolError::Unexpected(key.clone()))),
        None => Ok(()),
    }
}

fn optional_text(
    args: &Map<String, Value>,
    name: &'static str,
) -> Result<Option<String>, ErrorReport> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(fail(AppToolError::Text(name))),
    }
}

fn required_text(args: &Map<String, Value>, name: &'static str) -> Result<String, ErrorReport> {
    optional_text(args, name)?.ok_or_else(|| fail(AppToolError::Text(name)))
}

fn why(text: &str) -> Result<(), ErrorReport> {
    if text.trim().is_empty() || text.len() > MAX_WHY {
        return Err(fail(AppToolError::Why));
    }
    Ok(())
}

/// The place `name` and `id` name, checked against the state.
fn target(
    state: &Snapshot,
    name: &str,
    id: Option<&str>,
) -> Result<(Place, Option<String>), ErrorReport> {
    let place = Place::parse(name).ok_or_else(|| fail(AppToolError::Place(name.to_owned())))?;
    let label = place.name();
    let uuid = |kind| -> Result<Id, ErrorReport> {
        id.unwrap_or_default()
            .parse()
            .map_err(|_| fail(AppToolError::BadId(kind)))
    };
    match (place.takes(), id) {
        (Takes::Nothing, None) => {}
        (Takes::Nothing, Some(_)) => return Err(fail(AppToolError::NoId(label))),
        (Takes::Conversation, None) => {
            return Err(fail(AppToolError::NeedsId(label, "a conversation ID")));
        }
        (Takes::Conversation, Some(_)) => {
            let id = uuid("conversation")?;
            if state.thread(id).is_none() {
                return Err(fail(AppToolError::NoSuch("conversation")));
            }
        }
        (Takes::Agent, None) => return Err(fail(AppToolError::NeedsId(label, "an agent ID"))),
        (Takes::Agent, Some(agent)) => {
            if agent.is_empty()
                || agent.len() > MAX_AGENT_ID
                || !agent
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(fail(AppToolError::BadId("agent")));
            }
        }
        (Takes::Project, None) => {}
        (Takes::Project, Some(_)) => {
            let id = uuid("project")?;
            if !state.projects.iter().any(|project| project.id == id) {
                return Err(fail(AppToolError::NoSuch("project")));
            }
        }
    }
    Ok((place, id.map(str::to_owned)))
}

/// A request's place, once each proposed value is checked: settings shown
/// at that place, each once, and agent-guarded values in their shape.
fn check_request(state: &Snapshot, asked: &ChangeRequest) -> Result<Place, ErrorReport> {
    let (place, _) = target(state, &asked.place, asked.id.as_deref())?;
    let details = asked.details.as_deref().map(str::trim).unwrap_or_default();
    if (asked.changes.is_empty() && details.is_empty())
        || asked.changes.len() > MAX_CHANGES
        || asked
            .details
            .as_ref()
            .is_some_and(|d| d.len() > MAX_DETAILS)
    {
        return Err(fail(AppToolError::Request));
    }
    let mut seen = BTreeSet::new();
    let mut scratch = state.settings.clone();
    for change in &asked.changes {
        let setting =
            Setting::parse(&change.setting).map_err(|e| fail(AppToolError::Setting(e)))?;
        if setting.place() != place {
            return Err(fail(AppToolError::Elsewhere(
                setting.name(),
                setting.place().name(),
                place.name(),
            )));
        }
        if !seen.insert(setting) {
            return Err(fail(AppToolError::Twice(setting.name())));
        }
        if change.value.to_string().len() > MAX_VALUE {
            return Err(fail(AppToolError::TooLong(setting.name())));
        }
        if setting.guard() == Guard::Agent {
            setting
                .apply(&mut scratch, &change.value, |key| {
                    state.model(key).is_some()
                })
                .map_err(|e| fail(AppToolError::Setting(e)))?;
        }
    }
    Ok(place)
}

/// The requests `thread` made at `place`, newest first, with what the user
/// did with each.
fn your_requests(state: &Snapshot, thread: Id, place: Place) -> Vec<Value> {
    let Some(thread) = state.thread(thread) else {
        return vec![];
    };
    thread
        .app_requests
        .iter()
        .rev()
        .filter(|r| Place::parse(&r.request.place) == Some(place))
        .map(|r| {
            json!({
                "request": r.id,
                "state": r.state.name(),
                "why": r.request.why,
                "settings": r.request.changes.iter().map(|c| c.setting.as_str()).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// Whether an Activity event may be shown to any agent. Events scoped to
/// an owner (decision graphs belong to one agent, project or the gateway,
/// GRF-010) are left out; a new event kind must choose here.
fn shown_to_agents(kind: &EventKind) -> bool {
    match kind {
        EventKind::GraphChanged { .. } => false,
        EventKind::ThreadChanged { .. }
        | EventKind::ThreadCreated { .. }
        | EventKind::ThreadRenamed { .. }
        | EventKind::ThreadDeleted { .. }
        | EventKind::RunEnded { .. }
        | EventKind::CatalogChanged { .. }
        | EventKind::SettingsChanged
        | EventKind::BackendActivity { .. }
        | EventKind::ProjectChanged { .. }
        | EventKind::MessengerChanged { .. }
        | EventKind::McpServerChanged { .. }
        | EventKind::ExtensionChanged { .. }
        | EventKind::ApprovalRequested { .. }
        | EventKind::ApprovalResolved { .. }
        | EventKind::PromptRequested { .. }
        | EventKind::PromptResolved { .. }
        | EventKind::AppRequested { .. }
        | EventKind::AppRequestSettled { .. }
        | EventKind::JobChanged { .. }
        | EventKind::GoalChanged { .. }
        | EventKind::WorkItemChanged { .. }
        | EventKind::JoshuaChanged { .. }
        | EventKind::JoshuaRemoved { .. }
        | EventKind::DownloadChanged(_) => true,
    }
}

/// An agent as its page shows it: what it is for and what it may do. Its
/// personality and instructions stay its own.
fn described(agent: &a206_core::Agent) -> Value {
    let d = &agent.definition;
    let labels = |caps: &BTreeSet<Capability>| caps.iter().map(|c| c.label()).collect::<Vec<_>>();
    json!({
        "id": d.id,
        "name": d.name,
        "role": d.role,
        "function": d.function.label(),
        "disabled": d.disabled,
        "most_it_may_hold": labels(&agent.ceiling()),
        "on_every_project": labels(&d.everywhere),
        "hands_tickets_to": d.routes,
        "reviewers": d.reviewers,
        "skills": d.skills,
        "tickets_at_once": d.max_active,
    })
}

/// Every place, for an agent choosing one.
fn places() -> Value {
    Value::Array(
        Place::ALL
            .iter()
            .map(|place| {
                json!({
                    "place": place.name(),
                    "label": place.label(),
                    "about": place.about(),
                    "needs_id": match place.takes() {
                        Takes::Nothing => None,
                        Takes::Conversation => Some("conversation"),
                        Takes::Agent => Some("agent"),
                        Takes::Project => Some("project, optional"),
                    },
                    "only_the_user_changes_things_here": place.user_only(),
                    "settings": app::settings_at(*place).map(Setting::name).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// What `place` holds now.
fn read(state: &Snapshot, place: Place, id: Option<&str>) -> Value {
    let settings: Vec<Value> = app::settings_at(place)
        .map(|setting| {
            json!({
                "setting": setting.name(),
                "label": setting.label(),
                "value": setting.read(&state.settings),
                "you_may_change": setting.guard() == Guard::Agent,
            })
        })
        .collect();
    let mut value = json!({
        "place": place.name(),
        "label": place.label(),
        "about": place.about(),
        "only_the_user_changes_things_here": place.user_only(),
    });
    if !settings.is_empty() {
        value["settings"] = Value::Array(settings);
    }
    let conversation = |thread: &a206_core::Thread| {
        json!({
            "id": thread.id,
            "title": thread.title,
            "mode": thread.mode.label(),
            "state": state_name(&thread.state),
            "project": thread.project,
            "agent": thread.agent.as_ref().map(|agent| agent.id.clone()),
        })
    };
    let newest = |threads: Vec<&a206_core::Thread>| -> Value {
        let skip = threads.len().saturating_sub(MAX_LISTED);
        json!({
            "total": threads.len(),
            "listed": threads.iter().skip(skip).map(|t| conversation(t)).collect::<Vec<_>>(),
        })
    };
    match place {
        Place::Conversations | Place::Home => {
            value["conversations"] = newest(
                state
                    .threads
                    .iter()
                    .filter(|thread| thread.parent.is_none())
                    .collect(),
            );
        }
        Place::Conversation => {
            if let Some(thread) = id
                .and_then(|id| id.parse().ok())
                .and_then(|id| state.thread(id))
            {
                let mut about = conversation(thread);
                about["messages"] = json!(thread.messages.len());
                about["waiting_for_user"] = json!(thread.approvals.len() + thread.prompts.len());
                about["helpers"] = json!(
                    state
                        .threads
                        .iter()
                        .filter(|t| t.parent == Some(thread.id))
                        .count()
                );
                value["conversation"] = about;
            }
        }
        Place::Waiting => {
            value["waiting"] = Value::Array(
                state
                    .threads
                    .iter()
                    .map(|t| {
                        let requests = t
                            .app_requests
                            .iter()
                            .filter(|r| r.state == app::AppRequestState::Open)
                            .count();
                        (t, requests)
                    })
                    .filter(|(t, requests)| {
                        !t.approvals.is_empty() || !t.prompts.is_empty() || *requests > 0
                    })
                    .map(|(t, requests)| {
                        json!({
                            "conversation": t.id,
                            "title": t.title,
                            "approvals": t.approvals.len(),
                            "questions": t.prompts.len(),
                            "change_requests": requests,
                        })
                    })
                    .collect(),
            );
        }
        Place::Running => {
            value["running"] = newest(
                state
                    .threads
                    .iter()
                    .filter(|t| t.state == RunState::Running)
                    .collect(),
            );
        }
        Place::Projects => {
            value["projects"] = Value::Array(
                state
                    .projects
                    .iter()
                    .map(|p| json!({"id": p.id, "name": p.name, "folder": p.root}))
                    .collect(),
            );
        }
        Place::Agents | Place::Agent => {
            value["staffing"] = Value::Array(
                state
                    .staffing
                    .iter()
                    .filter(|s| id.is_none_or(|id| s.agent == id))
                    .map(|s| {
                        json!({
                            "agent": s.agent,
                            "project": s.project,
                            "permissions": s.capabilities.iter().map(|c| c.label()).collect::<Vec<_>>(),
                        })
                    })
                    .collect(),
            );
        }
        Place::Extensions => {
            value["extensions"] = Value::Array(
                state
                    .plugins
                    .iter()
                    .map(|p| {
                        json!({
                            "id": p.id,
                            "name": p.name,
                            "enabled": p.enabled,
                            "granted": p.granted.iter().map(|c| c.label()).collect::<Vec<_>>(),
                        })
                    })
                    .collect(),
            );
            value["proposals_waiting"] = json!(state.extension_proposals.len());
        }
        Place::Models => {
            value["joshua_instances"] = json!(state.joshua_instances.len());
            value["active_downloads"] = json!(
                state
                    .downloads
                    .iter()
                    .filter(|d| d.state.is_active())
                    .count()
            );
        }
        Place::Downloads => {
            value["downloads"] = Value::Array(
                state
                    .downloads
                    .iter()
                    .map(|d| json!({"id": d.id, "name": d.name, "state": format!("{:?}", d.state)}))
                    .collect(),
            );
        }
        Place::Joshua => {
            value["instances"] = Value::Array(
                state
                    .joshua_instances
                    .iter()
                    .map(|j| {
                        json!({
                            "id": j.config.id,
                            "name": j.config.name,
                            "state": format!("{:?}", j.run_state),
                        })
                    })
                    .collect(),
            );
        }
        Place::Messengers => {
            value["status"] = Value::Array(
                state
                    .messengers
                    .iter()
                    .map(|m| json!({"name": m.name, "state": format!("{:?}", m.state)}))
                    .collect(),
            );
        }
        Place::Schedules => {
            value["scheduled_messages"] = json!(state.jobs.len());
            value["see_also"] = json!("schedule and trigger tools, where offered");
        }
        Place::Appearance => {
            value["designs"] = json!(app::THEME_DESIGNS);
            value["palettes"] = json!(app::THEME_PALETTES);
        }
        Place::Work => value["see_also"] = json!("ticket tools, where offered"),
        Place::Graphs => value["see_also"] = json!("graph tools, where offered"),
        Place::Documents => {
            value["projects"] = Value::Array(
                state
                    .projects
                    .iter()
                    .map(|p| json!({"id": p.id, "name": p.name, "folder": p.root}))
                    .collect(),
            );
            value["see_also"] = json!("file and git tools, where offered");
        }
        Place::Memory => value["see_also"] = json!("memory tools, where offered"),
        Place::Activity
        | Place::General
        | Place::Connections
        | Place::Tools
        | Place::Security
        | Place::Gateway
        | Place::Import => {}
    }
    value
}

fn state_name(state: &RunState) -> &'static str {
    match state {
        RunState::Idle => "idle",
        RunState::Running => "running",
        RunState::Cancelling => "cancelling",
        RunState::Complete => "complete",
        RunState::Failed => "failed",
        RunState::Cancelled => "cancelled",
    }
}

#[cfg(test)]
mod tests;
