//! Subagents for the native run engine: a [`ToolHost`] that lets a model start
//! and supervise subagent conversations, as RustyClaw's `sessions_*` tools do.
//!
//! A subagent is an ordinary delegated thread, created through the same
//! `CreateSubagent` path as one the user creates: its model must be one the
//! user permitted for this conversation's subagents, and its grant is the
//! intersection of this conversation's grant, the requested capabilities and
//! its mode's ceiling. It gets least privilege (INV-011, RUN-056): only the
//! capabilities and tools the model names for the task, none by default.
//! Each named tool keeps this conversation's setting; every other tool is
//! denied unless the user sets it on the subagent, and these tools are
//! always denied, so it cannot delegate further unless the user permits that
//! on it. Every decision still takes the minimum along the delegation chain. The tools are offered only to conversations the user gave subagent
//! models, and each conversation denies them until the user permits them.
//!
//! The host holds a [`Delegator`], not the gateway: it can create, message,
//! cancel and read subagents, and nothing that changes a grant, a permission
//! or an approval. A model addresses only its own conversation's subagents.
use crate::{
    gateway::{Caller, Child, Delegator, Reservation, Spawn},
    tools::{self, ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope, ToolSpec},
};
use a206_core::{
    AgentProfiles, Capability, ErrorKind, ErrorReport, Id, Mode, ModelKey, RunState,
    ToolPermission, UnavailableTools,
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// Starts a subagent on a task.
pub const SPAWN: &str = "helper_spawn";
/// Sends a finished subagent another message.
pub const SEND: &str = "helper_send";
/// Lists this conversation's subagents.
pub const LIST: &str = "helper_list";
/// Shows one subagent's state and latest reply.
pub const STATUS: &str = "helper_status";
/// Waits for a subagent's run to end.
pub const WAIT: &str = "helper_wait";
/// Cancels a subagent's run.
pub const CANCEL: &str = "helper_cancel";
/// Pauses a subagent's run before its next model request.
pub const PAUSE: &str = "helper_pause";
/// Resumes a paused subagent.
pub const RESUME: &str = "helper_resume";
/// Every tool that starts or controls subagents; a subagent does not
/// inherit permission for them.
pub const ALL: [&str; 8] = [SPAWN, SEND, LIST, STATUS, WAIT, CANCEL, PAUSE, RESUME];
/// Reports a helper's status to the conversation that started it. Offered
/// to every helper, and allowed in one whose delegator named its tools
/// without naming it (RUN-059, `tools::task_scope`).
pub const REPORT: &str = "helper_report";
/// The source named when subagents cannot be listed.
pub const SOURCE: &str = "helpers";
/// Most conversations a delegating conversation may itself descend from.
pub const MAX_DEPTH: usize = 3;
/// Most subagents of one conversation running at once.
pub const MAX_RUNNING: usize = 8;
/// Longest `helper_wait`, in seconds.
pub const MAX_WAIT: u64 = 600;
const DEFAULT_WAIT: u64 = 60;
/// How often `helper_wait` re-reads a run this host did not start.
const POLL: Duration = Duration::from_millis(250);
/// Longest helper title.
const TITLE: usize = 80;
/// Most tools one subagent may be given.
pub const MAX_TOOLS: usize = 64;
/// Longest tool name a subagent may be given.
const TOOL_NAME: usize = 128;
/// The source named when agent profiles cannot be listed.
pub const PROFILES: &str = "agent profiles";
/// Longest profile summary offered to the model.
const SUMMARY: usize = 200;

/// Why a subagent tool call failed.
#[derive(Debug, thiserror::Error)]
pub enum DelegationToolError {
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("`{0}` has the wrong type")]
    Type(&'static str),
    #[error("unknown argument `{0}`")]
    Unknown(String),
    #[error("unknown helper tool `{0}`")]
    UnknownTool(String),
    #[error("`thread` is not a helper ID")]
    Id(#[source] uuid::Error),
    #[error("no helper of this conversation has that ID")]
    NotAChild,
    #[error("unknown mode `{0}`")]
    Mode(String),
    #[error("unknown capability `{0}`")]
    Capability(String),
    #[error("`tools` names at most {MAX_TOOLS} tools, each at most {TOOL_NAME} bytes")]
    Tools,
    #[error("a helper cannot be given `{0}`; the user permits delegation on it")]
    Withheld(String),
    #[error("the user has not permitted any helper models for this conversation")]
    NoModels,
    #[error("several helper models are permitted; name one with `model`")]
    ChooseModel,
    #[error("model `{0}` is not permitted for this conversation's helpers")]
    ModelDenied(String),
    #[error("model `{0}` matches several providers; name it as `provider/model`")]
    AmbiguousModel(String),
    #[error("helpers may delegate at most {limit} levels deep")]
    TooDeep { limit: usize },
    #[error("this conversation already has {limit} helpers running; wait for one to finish")]
    TooMany { limit: usize },
    #[error("the helper is starting; wait for it to begin, then send again")]
    Busy,
    #[error("`seconds` must be 1–{MAX_WAIT}")]
    WaitRange,
    #[error("`until` must be `end` or `report`")]
    Until,
    #[error("`title` must say what the helper is for, in 1–{TITLE} bytes")]
    Title,
    #[error(
        "`status` must be 1–{} bytes and `detail` at most {} bytes",
        a206_core::MAX_REPORT_STATUS,
        a206_core::MAX_REPORT_DETAIL
    )]
    ReportSize,
    #[error("`progress` must be 0–100")]
    Progress,
    #[error("this agent may not start helpers; the user can allow it on the agent")]
    NoSpawn,
    #[error("only a helper reports its status")]
    NotAHelper,
}
impl crate::error::Classified for DelegationToolError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Missing(_)
            | Self::Type(_)
            | Self::Unknown(_)
            | Self::Id(_)
            | Self::Mode(_)
            | Self::Capability(_)
            | Self::Tools
            | Self::ChooseModel
            | Self::AmbiguousModel(_)
            | Self::WaitRange
            | Self::Until
            | Self::Title
            | Self::ReportSize
            | Self::Progress
            | Self::NotAHelper => ErrorKind::InvalidRequest,
            Self::UnknownTool(_) | Self::NotAChild => ErrorKind::NotFound,
            Self::NoModels
            | Self::ModelDenied(_)
            | Self::Withheld(_)
            | Self::TooDeep { .. }
            | Self::NoSpawn => ErrorKind::PermissionDenied,
            Self::TooMany { .. } | Self::Busy => ErrorKind::Conflict,
        })
    }
}
fn fail(error: DelegationToolError) -> ErrorReport {
    crate::error::report(&error)
}

/// A run this host started, until it ends.
struct Started {
    run: Id,
    done: CancellationToken,
}
/// Ends a started run's record however its task ends, so waiters always wake.
struct Finish {
    runs: Arc<Mutex<Runs>>,
    delegator: Arc<Delegator>,
    reservation: Reservation,
    child: Id,
    run: Id,
    done: CancellationToken,
    refused: Option<ErrorReport>,
}
impl Finish {
    /// Record why the gateway refused the message, if it did.
    fn ended(&mut self, refused: Option<ErrorReport>) {
        self.refused = refused;
    }
}
impl Drop for Finish {
    fn drop(&mut self) {
        self.delegator.release(self.reservation);
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        if runs
            .active
            .get(&self.child)
            .is_some_and(|s| s.run == self.run)
        {
            runs.active.remove(&self.child);
            if let Some(report) = self.refused.take() {
                runs.refused.insert(self.child, report);
            }
        }
        self.done.cancel();
    }
}
/// What this host knows about the runs it started.
#[derive(Default)]
struct Runs {
    active: BTreeMap<Id, Started>,
    /// Messages the gateway refused to run, by subagent, until the next one.
    refused: BTreeMap<Id, ErrorReport>,
}

/// Offers the subagent tools to native runs.
pub struct DelegationHost {
    delegator: Arc<Delegator>,
    runs: Arc<Mutex<Runs>>,
}
impl DelegationHost {
    pub fn new(delegator: Delegator) -> Self {
        Self {
            delegator: Arc::new(delegator),
            runs: Arc::default(),
        }
    }

    /// Run `child` on `text` in the background. The run belongs to the
    /// gateway like any other: the user sees it in the subagent's thread and
    /// can cancel it. It is reserved under `caller`'s run before this
    /// returns, so cancelling `caller` cancels it even before it starts.
    fn start(&self, caller: Id, child: Id, text: String) -> Result<(), ErrorReport> {
        let reservation = self.delegator.reserve(caller, child)?;
        let run = Id::new_v4();
        let done = CancellationToken::new();
        {
            let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
            runs.refused.remove(&child);
            runs.active.insert(
                child,
                Started {
                    run,
                    done: done.clone(),
                },
            );
        }
        let delegator = self.delegator.clone();
        let mut finish = Finish {
            runs: self.runs.clone(),
            delegator: delegator.clone(),
            reservation,
            child,
            run,
            done,
            refused: None,
        };
        // Detached: the run outlives the tool call that started it, and ends
        // when it finishes, is cancelled or the gateway shuts down, which
        // cancels every run. Its outcome is stored in the subagent's thread.
        drop(tokio::spawn(async move {
            finish.ended(delegator.send(child, text, reservation).await.err());
        }));
        Ok(())
    }

    fn specs(caller: &Caller, profiles: &AgentProfiles) -> Vec<ToolSpec> {
        // A coordinator is offered its team's member profiles as recorded
        // when the team started, so the declaration stays whole if a file
        // goes; it must name one, and the gateway refuses any other or one
        // that can no longer be read.
        let team = caller.team.as_ref().filter(|_| caller.coordinates());
        let offered: Vec<(&str, &str, Option<&String>)> = match team {
            Some(team) => team
                .members
                .iter()
                .map(|m| (m.profile.as_str(), m.name.as_str(), m.description.as_ref()))
                .collect(),
            None => profiles
                .profiles
                .iter()
                .map(|p| (p.id.as_str(), p.name.as_str(), p.description.as_ref()))
                .collect(),
        };
        let thread = json!({"type": "string", "description": "The helper's ID, as helper_spawn or helper_list returned it."});
        let modes: Vec<Value> = Mode::ALL.iter().map(|m| json!(m)).collect();
        let capabilities: Vec<Value> = caller.capabilities.iter().map(|c| json!(c)).collect();
        let models: Vec<Value> = model_names(&caller.subagent_models)
            .into_values()
            .map(Value::String)
            .collect();
        let mut spawn = json!({
            "task": {"type": "string", "description": "Complete instructions for the helper."},
            "title": {"type": "string", "maxLength": TITLE, "description": "A short title saying what the helper is for, such as \"Find the flaky test\". The user sees it on the helper's card and in its conversation."},
            "mode": {"type": "string", "enum": modes, "description": "The helper's mode; defaults to the profile's, else yours."},
            "model": {"type": "string", "enum": models, "description": "Defaults to the profile's model, else your model when it is permitted for helpers."},
            "capabilities": {"type": "array", "items": {"type": "string", "enum": capabilities}, "description": "Only the capabilities the task needs. Omitted means none: it gets nothing of yours by default."},
            "tools": {"type": "array", "maxItems": MAX_TOOLS, "items": {"type": "string", "maxLength": TOOL_NAME}, "description": "Names of only the tools the task needs, from the ones you have. Omitted means none; each keeps at most your permission."}
        });
        // An agent's helpers work as that agent, in its function's mode,
        // or borrow an agent of its routes (RUN-050, RUN-053); profiles and
        // modes are for conversations without an agent.
        if caller.works_as_agent() {
            let map = spawn.as_object_mut().expect("an object");
            map.remove("mode");
            map["model"]["description"] =
                json!("Defaults to your model when it is one of your helper models.");
            if !caller.routes.is_empty() {
                map.insert(
                    "agent".into(),
                    json!({
                        "type": "string",
                        "enum": caller.routes,
                        "description": "Have the helper work as this agent of your routes, with its role, instructions and function, limited by its capabilities. It is still your helper: it acts for you, not for that agent. Omitted, it works as you.",
                    }),
                );
            }
        } else if !offered.is_empty() {
            let ids: Vec<Value> = offered.iter().map(|(id, ..)| json!(id)).collect();
            let summaries: Vec<String> = offered
                .iter()
                .map(|(id, name, description)| {
                    let summary = match description {
                        Some(description) => format!("{name}: {description}"),
                        None => name.to_string(),
                    };
                    format!("- {id}: {}", truncate(&summary, SUMMARY))
                })
                .collect();
            spawn["profile"] = json!({
                "type": "string",
                "enum": ids,
                "description": format!(
                    "{}, which sets its mode, model and extra instructions and limits its capabilities:\n{}",
                    match team {
                        Some(team) => format!("The member of team {} to give the task to: its agent profile", team.name),
                        None => "Start from one of the user's agent profiles".into(),
                    },
                    summaries.join("\n")
                ),
            });
        }
        let spec = |name: &str, description: &str, parameters: Value| ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
            capabilities: Default::default(),
            permission: ToolPermission::Allow,
            whole_output: false,
            // Starting, steering, pausing or stopping a helper spends or
            // holds the user's budget; listing, waiting and a helper's own
            // report only read or describe its own work.
            side_effects: matches!(name, SPAWN | SEND | CANCEL | PAUSE | RESUME),
            waits_for_user: false,
        };
        vec![
            spec(
                SPAWN,
                "Start a helper: a separate conversation that works on `task` in the background while you continue. Give it a `title` saying what it is for. It sees only the task, not this conversation, so include everything it needs. Give it the least it needs: name only the capabilities and tools the task requires, because it gets none by default and never more than you have. It reports its status with helper_report; read it with helper_status or helper_wait, steer it with helper_send, and pause, resume or cancel it.",
                json!({
                    "type": "object",
                    "properties": spawn,
                    "required": if team.is_some() { json!(["task", "title", "profile"]) } else { json!(["task", "title"]) },
                    "additionalProperties": false
                }),
            ),
            spec(
                SEND,
                "Send a helper another message. A helper whose run has ended continues in the background; a running one reads it before its next model request and answers it before ending.",
                json!({
                    "type": "object",
                    "properties": {"thread": thread, "message": {"type": "string"}},
                    "required": ["thread", "message"],
                    "additionalProperties": false
                }),
            ),
            spec(
                LIST,
                "List your helpers and whether each is running.",
                json!({"type": "object", "properties": {}, "additionalProperties": false}),
            ),
            spec(
                STATUS,
                "Show a helper's state, its latest reply and any failure.",
                json!({
                    "type": "object",
                    "properties": {"thread": thread},
                    "required": ["thread"],
                    "additionalProperties": false
                }),
            ),
            spec(
                WAIT,
                "Wait until a helper's run ends (or, with `until` set to `report`, until it reports a new status), or `seconds` pass, then show its status.",
                json!({
                    "type": "object",
                    "properties": {
                        "thread": thread,
                        "seconds": {"type": "integer", "minimum": 1, "maximum": MAX_WAIT, "description": format!("Defaults to {DEFAULT_WAIT}.")},
                        "until": {"type": "string", "enum": ["end", "report"], "description": "`end` (the default) waits for its run to end; `report` returns as soon as it reports a new status too."}
                    },
                    "required": ["thread"],
                    "additionalProperties": false
                }),
            ),
            spec(
                CANCEL,
                "Cancel a helper's run, and its own helpers' runs.",
                json!({
                    "type": "object",
                    "properties": {"thread": thread.clone()},
                    "required": ["thread"],
                    "additionalProperties": false
                }),
            ),
            spec(
                PAUSE,
                "Pause a running helper, and its own helpers, before their next model request, until helper_resume.",
                json!({
                    "type": "object",
                    "properties": {"thread": thread.clone()},
                    "required": ["thread"],
                    "additionalProperties": false
                }),
            ),
            spec(
                RESUME,
                "Resume a helper you paused.",
                json!({
                    "type": "object",
                    "properties": {"thread": thread},
                    "required": ["thread"],
                    "additionalProperties": false
                }),
            ),
        ]
    }

    /// The tool a helper reports its status with (RUN-059).
    fn report_spec() -> ToolSpec {
        ToolSpec {
            name: REPORT.into(),
            description: "Report where your task stands to the conversation that started you: it and the user see your latest report. Report when you start a distinct step, find something it should know, or are blocked; your final answer still goes in your reply.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "status": {"type": "string", "maxLength": a206_core::MAX_REPORT_STATUS, "description": "One line on where your work stands."},
                    "detail": {"type": "string", "maxLength": a206_core::MAX_REPORT_DETAIL, "description": "Findings so far, or what you are blocked on."},
                    "progress": {"type": "integer", "minimum": 0, "maximum": 100, "description": "How far through the task you think you are, in percent."}
                },
                "required": ["status"],
                "additionalProperties": false
            }),
            capabilities: Default::default(),
            permission: ToolPermission::Allow,
            whole_output: false,
            // It changes only the helper's own conversation.
            side_effects: false,
            waits_for_user: false,
        }
    }

    async fn run(&self, scope: &ToolScope, request: &ToolRequest) -> Result<Value, ErrorReport> {
        let arguments = &request.arguments;
        let (caller, children) = self.delegator.family(scope.thread)?;
        if request.name == REPORT {
            return self.report(scope, &caller, arguments);
        }
        if !caller.may_spawn {
            return Err(fail(DelegationToolError::NoSpawn));
        }
        match request.name.as_str() {
            SPAWN if caller.works_as_agent() => {
                check_keys(
                    arguments,
                    &["task", "title", "model", "capabilities", "tools", "agent"],
                )
                .map_err(fail)?;
                let task = text(arguments, "task")
                    .and_then(|t| t.ok_or(DelegationToolError::Missing("task")))
                    .map_err(fail)?;
                let title = title(arguments).map_err(fail)?;
                let requested = requested(arguments).map_err(fail)?;
                let tools = named_tools(arguments).map_err(fail)?;
                let borrow = text(arguments, "agent").map_err(fail)?;
                let model =
                    choose_model(&caller, text(arguments, "model").map_err(fail)?).map_err(fail)?;
                if caller.ancestors >= MAX_DEPTH {
                    return Err(fail(DelegationToolError::TooDeep { limit: MAX_DEPTH }));
                }
                if self.running(&children) >= MAX_RUNNING {
                    return Err(fail(DelegationToolError::TooMany { limit: MAX_RUNNING }));
                }
                let child = self
                    .delegator
                    .create_helper(scope.thread, title, model, requested, borrow, tools, &ALL)
                    .await?;
                self.start(scope.thread, child.id, task)?;
                Ok(json!({
                    "thread": child.id,
                    "title": child.title,
                    "mode": child.mode,
                    "model": child.model.as_ref().map(|m| &m.model),
                    "capabilities": child.capabilities,
                    "tools": child.tools,
                    "works_as": child.works_as,
                    "state": "running",
                }))
            }
            SPAWN => {
                check_keys(
                    arguments,
                    &[
                        "task",
                        "title",
                        "mode",
                        "model",
                        "capabilities",
                        "tools",
                        "profile",
                    ],
                )
                .map_err(fail)?;
                let task = text(arguments, "task")
                    .and_then(|t| t.ok_or(DelegationToolError::Missing("task")))
                    .map_err(fail)?;
                let title = title(arguments).map_err(fail)?;
                let profile = match text(arguments, "profile").map_err(fail)? {
                    Some(id) => Some(self.delegator.profile(id).await?),
                    None if caller.coordinates() => {
                        return Err(crate::error::report(
                            &crate::agent_teams::TeamError::MemberRequired,
                        ));
                    }
                    None => None,
                };
                let mode = match text(arguments, "mode").map_err(fail)? {
                    Some(mode) => parse(&mode).ok_or(DelegationToolError::Mode(mode)),
                    None => Ok(profile.as_ref().and_then(|p| p.mode).unwrap_or(caller.mode)),
                }
                .map_err(fail)?;
                let requested = requested(arguments).map_err(fail)?;
                let tools = named_tools(arguments).map_err(fail)?;
                let named = text(arguments, "model").map_err(fail)?;
                let from_profile = match (&named, &profile) {
                    (None, Some(profile)) => self
                        .delegator
                        .profile_model(profile, &caller.subagent_models)?,
                    _ => None,
                };
                let model = match from_profile {
                    Some(model) => model,
                    None => choose_model(&caller, named).map_err(fail)?,
                };
                if caller.ancestors >= MAX_DEPTH {
                    return Err(fail(DelegationToolError::TooDeep { limit: MAX_DEPTH }));
                }
                if self.running(&children) >= MAX_RUNNING {
                    return Err(fail(DelegationToolError::TooMany { limit: MAX_RUNNING }));
                }
                let child = self
                    .delegator
                    .create(
                        scope.thread,
                        Spawn {
                            title,
                            mode,
                            model,
                            requested,
                            profile: profile.map(|p| p.id),
                        },
                        tools,
                        &ALL,
                    )
                    .await?;
                self.start(scope.thread, child.id, task)?;
                Ok(json!({
                    "thread": child.id,
                    "title": child.title,
                    "mode": child.mode,
                    "model": child.model.as_ref().map(|m| &m.model),
                    "capabilities": child.capabilities,
                    "tools": child.tools,
                    "profile": child.profile,
                    "state": "running",
                }))
            }
            SEND => {
                check_keys(arguments, &["thread", "message"]).map_err(fail)?;
                let child = find(&children, arguments).map_err(fail)?;
                let message = text(arguments, "message")
                    .and_then(|t| t.ok_or(DelegationToolError::Missing("message")))
                    .map_err(fail)?;
                if child.state == RunState::Running {
                    self.delegator.steer(child.id, message).await?;
                    return Ok(json!({"thread": child.id, "state": "running", "steered": true}));
                }
                if child.state == RunState::Cancelling || self.started(child.id).is_some() {
                    return Err(fail(DelegationToolError::Busy));
                }
                if self.running(&children) >= MAX_RUNNING {
                    return Err(fail(DelegationToolError::TooMany { limit: MAX_RUNNING }));
                }
                self.start(scope.thread, child.id, message)?;
                Ok(json!({"thread": child.id, "state": "running"}))
            }
            LIST => {
                check_keys(arguments, &[]).map_err(fail)?;
                Ok(Value::Array(
                    children
                        .iter()
                        .map(|child| {
                            json!({
                                "thread": child.id,
                                "title": child.title,
                                "mode": child.mode,
                                "profile": child.profile,
                                "works_as": child.works_as,
                                "state": self.state(child),
                                "paused": child.paused,
                                "report": child.report.as_ref().map(|r| &r.status),
                            })
                        })
                        .collect(),
                ))
            }
            STATUS => {
                check_keys(arguments, &["thread"]).map_err(fail)?;
                let child = find(&children, arguments).map_err(fail)?;
                Ok(self.status(child))
            }
            WAIT => {
                check_keys(arguments, &["thread", "seconds", "until"]).map_err(fail)?;
                let child = find(&children, arguments).map_err(fail)?;
                let seconds = match arguments.get("seconds") {
                    None | Some(Value::Null) => Ok(DEFAULT_WAIT),
                    Some(Value::Number(n)) => n
                        .as_u64()
                        .filter(|s| (1..=MAX_WAIT).contains(s))
                        .ok_or(DelegationToolError::WaitRange),
                    Some(_) => Err(DelegationToolError::Type("seconds")),
                }
                .map_err(fail)?;
                let on_report = match text(arguments, "until").map_err(fail)?.as_deref() {
                    None | Some("end") => false,
                    Some("report") => true,
                    Some(_) => return Err(fail(DelegationToolError::Until)),
                };
                let id = child.id;
                let seen = child.report.as_ref().map_or(0, |r| r.number);
                // Waiting is cancel-safe: dropping this call stops only the wait.
                let limit = Duration::from_secs(seconds);
                let wait = async {
                    if on_report {
                        tokio::select! {
                            ended = self.ended(scope.thread, id) => ended,
                            reported = self.reported(scope.thread, id, seen) => reported,
                        }
                    } else {
                        self.ended(scope.thread, id).await
                    }
                };
                let ended = match tokio::time::timeout(limit, wait).await {
                    Ok(result) => {
                        result?;
                        true
                    }
                    Err(_) => false,
                };
                let (_, children) = self.delegator.family(scope.thread)?;
                let child = children
                    .iter()
                    .find(|c| c.id == id)
                    .ok_or_else(|| fail(DelegationToolError::NotAChild))?;
                let mut status = self.status(child);
                if !ended {
                    status["waited_seconds"] = json!(seconds);
                }
                Ok(status)
            }
            CANCEL => {
                check_keys(arguments, &["thread"]).map_err(fail)?;
                let child = find(&children, arguments).map_err(fail)?;
                self.delegator.cancel(child.id).await?;
                Ok(json!({"thread": child.id, "state": "cancelling"}))
            }
            PAUSE | RESUME => {
                check_keys(arguments, &["thread"]).map_err(fail)?;
                let child = find(&children, arguments).map_err(fail)?;
                let pause = request.name == PAUSE;
                self.delegator.pause(child.id, pause).await?;
                Ok(json!({"thread": child.id, "paused": pause}))
            }
            other => Err(fail(DelegationToolError::UnknownTool(other.into()))),
        }
    }

    /// Record a helper's report to its parent (RUN-059).
    fn report(
        &self,
        scope: &ToolScope,
        caller: &Caller,
        arguments: &Map<String, Value>,
    ) -> Result<Value, ErrorReport> {
        check_keys(arguments, &["status", "detail", "progress"]).map_err(fail)?;
        if !caller.has_parent {
            return Err(fail(DelegationToolError::NotAHelper));
        }
        let status = text(arguments, "status")
            .and_then(|t| t.ok_or(DelegationToolError::Missing("status")))
            .map_err(fail)?;
        let status = status.trim().to_owned();
        let detail = text(arguments, "detail")
            .map_err(fail)?
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty());
        if status.is_empty()
            || status.len() > a206_core::MAX_REPORT_STATUS
            || detail
                .as_ref()
                .is_some_and(|d| d.len() > a206_core::MAX_REPORT_DETAIL)
        {
            return Err(fail(DelegationToolError::ReportSize));
        }
        let progress = match arguments.get("progress") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => Some(
                n.as_u64()
                    .filter(|p| *p <= 100)
                    .and_then(|p| u8::try_from(p).ok())
                    .ok_or(DelegationToolError::Progress)
                    .map_err(fail)?,
            ),
            Some(_) => return Err(fail(DelegationToolError::Type("progress"))),
        };
        let report = self
            .delegator
            .report(scope.thread, status, detail, progress)?;
        Ok(json!({"reported": report.number}))
    }
    /// Returns once `child` has reported a status numbered above `seen`.
    async fn reported(&self, caller: Id, child: Id, seen: u64) -> Result<(), ErrorReport> {
        loop {
            let (_, children) = self.delegator.family(caller)?;
            let newer = children
                .iter()
                .find(|c| c.id == child)
                .ok_or_else(|| fail(DelegationToolError::NotAChild))?
                .report
                .as_ref()
                .is_some_and(|r| r.number > seen);
            if newer {
                return Ok(());
            }
            tokio::time::sleep(POLL).await;
        }
    }
    /// Subagents active (`Running` or `Cancelling`), or started here and about to run.
    fn running(&self, children: &[Child]) -> usize {
        let runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        children
            .iter()
            .filter(|c| c.state.is_active() || runs.active.contains_key(&c.id))
            .count()
    }
    /// Returns once `child` has no run: one this host started ends when its
    /// task does; any other (one the user started) is re-read every [`POLL`].
    async fn ended(&self, caller: Id, child: Id) -> Result<(), ErrorReport> {
        loop {
            if let Some(done) = self.started(child) {
                done.cancelled().await;
            }
            let (_, children) = self.delegator.family(caller)?;
            let running = children
                .iter()
                .any(|c| c.id == child && c.state.is_active());
            if !running && self.started(child).is_none() {
                return Ok(());
            }
            tokio::time::sleep(POLL).await;
        }
    }
    fn started(&self, child: Id) -> Option<CancellationToken> {
        let runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        runs.active.get(&child).map(|s| s.done.clone())
    }
    /// A run this host started counts as running until the gateway has
    /// stored its outcome, even before the thread shows it.
    fn state(&self, child: &Child) -> &'static str {
        {
            let runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
            if runs.active.contains_key(&child.id) {
                return "running";
            }
            if !child.state.is_active() && runs.refused.contains_key(&child.id) {
                return "refused";
            }
        }
        match child.state {
            RunState::Idle => "idle",
            RunState::Running => "running",
            RunState::Cancelling => "cancelling",
            RunState::Complete => "complete",
            RunState::Failed => "failed",
            RunState::Cancelled => "cancelled",
        }
    }
    fn status(&self, child: &Child) -> Value {
        let refused = self
            .runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refused
            .get(&child.id)
            .cloned();
        let state = self.state(child);
        let error = match state {
            "refused" => refused.as_ref(),
            _ => child.error.as_ref(),
        };
        // Keep the reply within one tool result, with room for the rest.
        let reply = child
            .reply
            .as_deref()
            .map(|reply| truncate(reply, tools::MAX_OUTPUT - 4096));
        json!({
            "thread": child.id,
            "title": child.title,
            "state": state,
            "reply": reply,
            "error": error.map(|e| &e.message),
            "waiting_for_approval": child.approvals,
            "paused": child.paused,
            "report": child.report.as_ref().map(|r| json!({
                "status": r.status,
                "detail": r.detail,
                "progress": r.progress,
                "number": r.number,
            })),
        })
    }
}

/// The name the model uses for each permitted model: its own name, or
/// `provider/model` where several providers offer the same name.
fn model_names(models: &BTreeSet<ModelKey>) -> BTreeMap<ModelKey, String> {
    models
        .iter()
        .map(|key| {
            let shared = models
                .iter()
                .filter(|other| other.model == key.model)
                .count()
                > 1;
            let name = if shared {
                format!("{}/{}", key.provider, key.model)
            } else {
                key.model.clone()
            };
            (key.clone(), name)
        })
        .collect()
}
fn choose_model(caller: &Caller, named: Option<String>) -> Result<ModelKey, DelegationToolError> {
    let permitted = &caller.subagent_models;
    if permitted.is_empty() {
        return Err(DelegationToolError::NoModels);
    }
    let Some(named) = named else {
        if let Some(own) = caller.model.as_ref().filter(|m| permitted.contains(m)) {
            return Ok(own.clone());
        }
        let mut models = permitted.iter();
        return match (models.next(), models.next()) {
            (Some(only), None) => Ok(only.clone()),
            _ => Err(DelegationToolError::ChooseModel),
        };
    };
    if let Some(key) = permitted
        .iter()
        .find(|key| format!("{}/{}", key.provider, key.model) == named)
    {
        return Ok(key.clone());
    }
    let mut matching = permitted.iter().filter(|key| key.model == named);
    match (matching.next(), matching.next()) {
        (Some(key), None) => Ok(key.clone()),
        (Some(_), Some(_)) => Err(DelegationToolError::AmbiguousModel(named)),
        (None, _) => Err(DelegationToolError::ModelDenied(named)),
    }
}
fn find<'a>(
    children: &'a [Child],
    arguments: &Map<String, Value>,
) -> Result<&'a Child, DelegationToolError> {
    let id: Id = text(arguments, "thread")?
        .ok_or(DelegationToolError::Missing("thread"))?
        .parse()
        .map_err(DelegationToolError::Id)?;
    children
        .iter()
        .find(|c| c.id == id)
        .ok_or(DelegationToolError::NotAChild)
}
fn parse<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_value(Value::String(name.into())).ok()
}
/// The helper's title: required, saying what it is for (RUN-058).
fn title(arguments: &Map<String, Value>) -> Result<String, DelegationToolError> {
    let title = text(arguments, "title")?
        .ok_or(DelegationToolError::Missing("title"))?
        .trim()
        .to_owned();
    if title.is_empty() || title.len() > TITLE || title.contains('\n') {
        return Err(DelegationToolError::Title);
    }
    Ok(title)
}
fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.into();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}
/// The capabilities a spawn names. Least privilege: nothing unless named
/// (RUN-056).
fn requested(arguments: &Map<String, Value>) -> Result<BTreeSet<Capability>, DelegationToolError> {
    match arguments.get("capabilities") {
        None | Some(Value::Null) => Ok(BTreeSet::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(name) => parse::<Capability>(name)
                    .ok_or_else(|| DelegationToolError::Capability(name.clone())),
                _ => Err(DelegationToolError::Type("capabilities")),
            })
            .collect(),
        Some(_) => Err(DelegationToolError::Type("capabilities")),
    }
}
/// The tools a spawn names: at most [`MAX_TOOLS`] names, none of them a
/// subagent tool (those stay the user's to permit, RUN-052).
fn named_tools(arguments: &Map<String, Value>) -> Result<BTreeSet<String>, DelegationToolError> {
    let items = match arguments.get("tools") {
        None | Some(Value::Null) => return Ok(BTreeSet::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(DelegationToolError::Type("tools")),
    };
    if items.len() > MAX_TOOLS {
        return Err(DelegationToolError::Tools);
    }
    items
        .iter()
        .map(|item| match item {
            Value::String(name) if name.is_empty() || name.len() > TOOL_NAME => {
                Err(DelegationToolError::Tools)
            }
            Value::String(name) if ALL.contains(&name.as_str()) => {
                Err(DelegationToolError::Withheld(name.clone()))
            }
            Value::String(name) => Ok(name.clone()),
            _ => Err(DelegationToolError::Type("tools")),
        })
        .collect()
}

fn check_keys(arguments: &Map<String, Value>, known: &[&str]) -> Result<(), DelegationToolError> {
    match arguments.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(DelegationToolError::Unknown(key.clone())),
        None => Ok(()),
    }
}
fn text(
    arguments: &Map<String, Value>,
    key: &'static str,
) -> Result<Option<String>, DelegationToolError> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(DelegationToolError::Type(key)),
    }
}

impl ToolHost for DelegationHost {
    /// The tools that start and control helpers are offered only to
    /// conversations that may start them: with subagent models and, for an
    /// agent's own conversation, holding [`Capability::SpawnAgent`]. A
    /// helper is offered `helper_report`.
    fn list<'a>(&'a self, scope: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async move {
            match self.delegator.family(scope.thread) {
                Ok((caller, _)) if caller.subagent_models.is_empty() || !caller.may_spawn => {
                    ToolListing {
                        tools: if caller.has_parent {
                            vec![Self::report_spec()]
                        } else {
                            vec![]
                        },
                        unavailable: vec![],
                    }
                }
                Ok((caller, _)) => {
                    // Without its profiles the tools still work; the model
                    // and the user see why no profile is offered.
                    let (profiles, unavailable) = match self.delegator.profiles().await {
                        Ok(profiles) => (profiles, vec![]),
                        Err(report) => {
                            crate::error::record("list_agent_profiles", &report);
                            (
                                AgentProfiles::default(),
                                vec![UnavailableTools {
                                    source: PROFILES.into(),
                                    error: report,
                                }],
                            )
                        }
                    };
                    let mut tools = Self::specs(&caller, &profiles);
                    if caller.has_parent {
                        tools.push(Self::report_spec());
                    }
                    ToolListing { tools, unavailable }
                }
                Err(report) => {
                    crate::error::record("list_subagent_tools", &report);
                    ToolListing {
                        tools: vec![],
                        unavailable: vec![UnavailableTools {
                            source: SOURCE.into(),
                            error: report,
                        }],
                    }
                }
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
                text: value.to_string(),
                is_error: false,
            })
        })
    }
}

#[cfg(test)]
mod tests;
