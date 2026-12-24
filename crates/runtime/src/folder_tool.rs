//! The native `request_folder_access` tool: an agent asks the user to let it
//! read, or read and write, a folder outside its project, and its run waits
//! for the answer (FILE-010..FILE-022).
//!
//! The request is published in the conversation ([`FolderRequest`]); only
//! [`Command::AnswerFolderRequest`](a206_core::Command::AnswerFolderRequest)
//! from a client answers it, and the gateway records the grant itself while
//! it holds the state lock. The tool uses no capability and grants nothing
//! on its own; a request expires with its call, when the run is cancelled,
//! its permission is withdrawn or the gateway restarts.
use crate::{
    folders::{FolderError, Protected},
    provider::now,
    store::{Store, StoreError},
    tools::{ToolHost, ToolListing, ToolOutput, ToolRequest, ToolScope, ToolSpec},
};
use a206_core::{
    ErrorKind, ErrorReport, EventKind, Id, ToolPermission,
    folders::{
        FolderAnswer, FolderAnswerError, FolderGrant, FolderHolder, FolderLifetime, FolderRequest,
        MAX_PATH, MAX_REASON,
    },
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};
use tokio::sync::oneshot;

pub(crate) const NAME: &str = "request_folder_access";

/// Why a folder could not be asked for, or a request answered.
#[derive(Debug, thiserror::Error)]
pub enum FolderRequestError {
    #[error("`path` must be an absolute path (or start with `~/`) of at most {MAX_PATH} bytes")]
    Path,
    #[error("`reason` must be text of 1 to {MAX_REASON} characters")]
    Reason,
    #[error("`write` must be true or false")]
    Write,
    #[error("unexpected argument `{0}`")]
    Unexpected(String),
    #[error(transparent)]
    Folder(#[from] FolderError),
    #[error("this request is no longer waiting for an answer")]
    NotPending,
    #[error("the answer does not fit the request")]
    Answer(#[source] FolderAnswerError),
    #[error("could not record the request or grant")]
    Store(#[source] StoreError),
    #[error("the conversation asking no longer exists")]
    Thread(#[source] StoreError),
    #[error("could not check the folder")]
    Join(#[source] tokio::task::JoinError),
}
impl crate::error::Classified for FolderRequestError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Path | Self::Reason | Self::Write | Self::Unexpected(_) | Self::Answer(_) => {
                ErrorKind::InvalidRequest
            }
            Self::Folder(error) => return crate::error::classify(error),
            Self::NotPending | Self::Thread(_) => ErrorKind::NotFound,
            Self::Store(error) => return crate::error::classify(error),
            Self::Join(_) => ErrorKind::Internal,
        })
    }
}

/// How a request ended, for the model.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Granted(FolderGrant),
    Denied,
}

struct Waiting {
    thread: Id,
    answer: oneshot::Sender<Outcome>,
}

/// Requests waiting for the user, shared by the tool host and the gateway's
/// `AnswerFolderRequest` handler.
pub(crate) struct FolderRequests {
    store: Arc<Mutex<Store>>,
    waiting: Mutex<BTreeMap<Id, Waiting>>,
}
impl FolderRequests {
    pub(crate) fn new(store: Arc<Mutex<Store>>) -> Self {
        Self {
            store,
            waiting: Mutex::default(),
        }
    }
    /// Record the user's answer to `request` in `thread`: a grant is added
    /// to the settings and the request withdrawn in one persist, then the
    /// waiting run is told. A request is answered at most once.
    pub(crate) fn answer(
        &self,
        thread: Id,
        request: Id,
        answer: FolderAnswer,
    ) -> Result<(), FolderRequestError> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if !waiting
            .get(&request)
            .is_some_and(|pending| pending.thread == thread)
        {
            return Err(FolderRequestError::NotPending);
        }
        let outcome = {
            let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            let asked = store
                .thread(thread)
                .map_err(FolderRequestError::Thread)?
                .folder_requests
                .iter()
                .find(|pending| pending.id == request)
                .cloned()
                .ok_or(FolderRequestError::NotPending)?;
            asked.check(&answer).map_err(FolderRequestError::Answer)?;
            let at = now();
            let outcome = match answer {
                FolderAnswer::Deny => Outcome::Denied,
                FolderAnswer::Grant { write, lifetime } => {
                    Outcome::Granted(grant(&asked, thread, write, lifetime, at))
                }
            };
            let previous = store.state.clone();
            let result = (|| {
                if let Outcome::Granted(grant) = &outcome {
                    crate::folders::add(&mut store.state, grant.clone(), at)?;
                }
                store
                    .thread_mut(thread)
                    .map_err(FolderRequestError::Thread)?
                    .folder_requests
                    .retain(|pending| pending.id != request);
                store
                    .persist(Some(EventKind::SettingsChanged))
                    .map_err(FolderRequestError::Store)
            })();
            if let Err(error) = result {
                store.state = previous;
                return Err(error);
            }
            outcome
        };
        let pending = waiting
            .remove(&request)
            .ok_or(FolderRequestError::NotPending)?;
        // Fails only if the call ended this instant; the grant stays, as the
        // user gave it, and the request is already withdrawn.
        if pending.answer.send(outcome).is_err() {
            tracing::debug!(%thread, %request, "a folder request's call ended as it was answered");
        }
        Ok(())
    }
    /// Register the waiter for `request`, then publish it in `thread`, so a
    /// client that sees the request can always answer it.
    fn ask(&self, thread: Id, request: FolderRequest) -> Result<Asked<'_>, FolderRequestError> {
        let (sender, receiver) = oneshot::channel();
        let id = request.id;
        self.waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id,
                Waiting {
                    thread,
                    answer: sender,
                },
            );
        let published = {
            let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
            match store.thread_mut(thread) {
                Err(error) => Err(FolderRequestError::Thread(error)),
                Ok(state) => {
                    state.folder_requests.push(request);
                    store
                        .persist(Some(EventKind::ThreadChanged { id: thread }))
                        .map_err(|error| {
                            if let Ok(state) = store.thread_mut(thread) {
                                state.folder_requests.retain(|pending| pending.id != id);
                            }
                            FolderRequestError::Store(error)
                        })
                }
            }
        };
        if let Err(error) = published {
            self.waiting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            return Err(error);
        }
        Ok(Asked {
            requests: self,
            thread,
            request: id,
            receiver: Some(receiver),
        })
    }
    /// Withdraw `request` from its thread if it is still there.
    fn withdraw(&self, thread: Id, request: Id) {
        let waited = self
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&request);
        if waited.is_none() {
            // Answered: the answer already withdrew it.
            return;
        }
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(state) = store.thread_mut(thread) else {
            // The conversation was deleted; nothing is left to withdraw.
            return;
        };
        state
            .folder_requests
            .retain(|pending| pending.id != request);
        if let Err(error) = store.persist(Some(EventKind::ThreadChanged { id: thread })) {
            // Called from a drop as well, so the failure cannot propagate; a
            // restart clears stale requests.
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                %thread,
                %request,
                "could not withdraw a folder request"
            );
        }
    }
}

/// The grant an answer gives.
fn grant(
    asked: &FolderRequest,
    thread: Id,
    write: bool,
    lifetime: FolderLifetime,
    at: u64,
) -> FolderGrant {
    let reason = Some(asked.reason.clone());
    let path = asked.path.clone();
    match lifetime {
        FolderLifetime::For { seconds } => crate::folders::for_conversation(
            thread,
            path,
            write,
            Some(at.saturating_add(seconds)),
            reason,
            at,
        ),
        FolderLifetime::Conversation => {
            crate::folders::for_conversation(thread, path, write, None, reason, at)
        }
        FolderLifetime::Always => FolderGrant {
            id: Id::new_v4(),
            path,
            write,
            holder: match &asked.agent {
                Some(agent) => FolderHolder::Agent { id: agent.clone() },
                None => FolderHolder::Conversations,
            },
            expires_at: None,
            reason,
            granted_at: at,
        },
    }
}

/// A published request. Dropping it (the call was cancelled or revoked)
/// withdraws it.
struct Asked<'a> {
    requests: &'a FolderRequests,
    thread: Id,
    request: Id,
    receiver: Option<oneshot::Receiver<Outcome>>,
}
impl Asked<'_> {
    async fn wait(mut self) -> Option<Outcome> {
        self.receiver.take()?.await.ok()
    }
}
impl Drop for Asked<'_> {
    fn drop(&mut self) {
        self.requests.withdraw(self.thread, self.request);
    }
}

/// What a call asks for, before the folder is checked.
#[derive(Debug, PartialEq)]
struct Asking {
    path: String,
    write: bool,
    reason: String,
}

fn parse(arguments: &Map<String, Value>) -> Result<Asking, FolderRequestError> {
    if let Some(name) = arguments
        .keys()
        .find(|name| !matches!(name.as_str(), "path" | "write" | "reason"))
    {
        return Err(FolderRequestError::Unexpected(name.clone()));
    }
    let path = arguments
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty() && path.len() <= MAX_PATH)
        .ok_or(FolderRequestError::Path)?
        .to_owned();
    let reason = arguments
        .get("reason")
        .and_then(Value::as_str)
        .filter(|reason| !reason.trim().is_empty() && reason.chars().count() <= MAX_REASON)
        .ok_or(FolderRequestError::Reason)?
        .to_owned();
    let write = match arguments.get("write") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(write)) => *write,
        Some(_) => return Err(FolderRequestError::Write),
    };
    Ok(Asking {
        path,
        write,
        reason,
    })
}

/// The directory a request names: the path itself, or a file's directory,
/// checked as a grant would be.
fn folder(path: &str, protected: &Protected) -> Result<PathBuf, FolderRequestError> {
    let home = crate::folders::home();
    let absolute =
        crate::folders::absolute(path, home.as_deref()).ok_or(FolderRequestError::Path)??;
    let directory = match std::fs::metadata(&absolute) {
        Ok(meta) if !meta.is_dir() => absolute
            .parent()
            .map(std::path::Path::to_owned)
            .unwrap_or(absolute),
        _ => absolute,
    };
    Ok(protected.folder(&directory)?)
}

/// What the model receives.
fn reply(path: &std::path::Path, outcome: Option<Outcome>) -> ToolOutput {
    let value = match outcome {
        Some(Outcome::Granted(grant)) => json!({
            "granted": true,
            "path": grant.path,
            "write": grant.write,
            "expires_at": grant.expires_at,
            "note": "Use absolute paths below this folder with the file tools.",
        }),
        Some(Outcome::Denied) => json!({ "granted": false, "path": path }),
        // The waiter vanished without an answer: the run is ending.
        None => json!({ "granted": false, "path": path, "expired": true }),
    };
    ToolOutput {
        text: value.to_string(),
        is_error: false,
    }
}

/// Offers `request_folder_access` to native runs.
pub struct FolderRequestHost {
    requests: Arc<FolderRequests>,
    protected: Protected,
}
impl FolderRequestHost {
    pub(crate) fn new(requests: Arc<FolderRequests>, protected: Protected) -> Self {
        Self {
            requests,
            protected,
        }
    }
    pub(crate) fn spec() -> ToolSpec {
        ToolSpec {
            whole_output: false,
            side_effects: false,
            waits_for_user: true,
            name: NAME.into(),
            description: "Ask the user to let you use a folder on their computer outside your \
                project, and wait for the answer. Say why in `reason`. Ask for `write` only \
                when you must create or change files. The user may grant it for a while, for \
                this conversation or always, may grant reading only, or may refuse. Once \
                granted, the file tools (list_directory, read_text_file, path_info, disk_space, \
                find_files, search_text, and with write access write_text_file, edit_text_file, \
                apply_patch, create_directory, move_path, copy_path, delete_path) take absolute \
                paths below the folder."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "maxLength": MAX_PATH,
                        "description": "The folder, as an absolute path or one starting with `~/`. A file's path asks for its folder."
                    },
                    "write": {
                        "type": "boolean",
                        "description": "Whether you need to create or change files there (default false)."
                    },
                    "reason": {
                        "type": "string",
                        "maxLength": MAX_REASON,
                        "description": "What you need the folder for, as the user should read it."
                    }
                },
                "required": ["path", "reason"],
                "additionalProperties": false
            }),
            capabilities: Default::default(),
            permission: ToolPermission::Allow,
        }
    }
}

impl ToolHost for FolderRequestHost {
    fn list<'a>(&'a self, _scope: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async move {
            ToolListing {
                tools: vec![Self::spec()],
                unavailable: vec![],
            }
        })
    }
    /// Cancel-safe: dropping the future withdraws the request.
    fn call<'a>(
        &'a self,
        scope: &'a ToolScope,
        request: ToolRequest,
    ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>> {
        Box::pin(async move {
            let result = async {
                if request.name != NAME {
                    return Err(FolderRequestError::Unexpected(request.name));
                }
                let asking = parse(&request.arguments)?;
                let protected = self.protected.clone();
                let path = asking.path.clone();
                let path = tokio::task::spawn_blocking(move || folder(&path, &protected))
                    .await
                    .map_err(FolderRequestError::Join)??;
                let (agent, helper) = {
                    let store = self
                        .requests
                        .store
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let thread = store
                        .thread(scope.thread)
                        .map_err(FolderRequestError::Thread)?;
                    let held = crate::folders::current(&store.state, scope.thread, now());
                    // Already granted: nothing to ask.
                    if let Some(found) = held
                        .iter()
                        .find(|f| path.starts_with(&f.path) && (f.write || !asking.write))
                    {
                        return Ok(ToolOutput {
                            text: json!({
                                "granted": true,
                                "path": found.path,
                                "write": found.write,
                                "note": "Already granted. Use absolute paths below this folder with the file tools.",
                            })
                            .to_string(),
                            is_error: false,
                        });
                    }
                    (
                        thread.agent.as_ref().map(|agent| agent.id.clone()),
                        thread.parent.is_some(),
                    )
                };
                let pending = FolderRequest {
                    id: Id::new_v4(),
                    call: request.call,
                    path: path.clone(),
                    write: asking.write,
                    reason: asking.reason,
                    agent,
                    helper,
                    requested_at: now(),
                };
                let asked = self.requests.ask(scope.thread, pending)?;
                Ok(reply(&path, asked.wait().await))
            };
            result.await.map_err(|error| crate::error::report(&error))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    #[test]
    fn requests_are_bounded() {
        assert_eq!(
            parse(&args(json!({ "path": "/a", "reason": "r" }))).unwrap(),
            Asking {
                path: "/a".into(),
                write: false,
                reason: "r".into()
            }
        );
        for (bad, expected) in [
            (json!({ "reason": "r" }), "Path"),
            (json!({ "path": "", "reason": "r" }), "Path"),
            (json!({ "path": "/a" }), "Reason"),
            (json!({ "path": "/a", "reason": " " }), "Reason"),
            (
                json!({ "path": "/a", "reason": "x".repeat(MAX_REASON + 1) }),
                "Reason",
            ),
            (
                json!({ "path": "/a", "reason": "r", "write": "yes" }),
                "Write",
            ),
            (
                json!({ "path": "/a", "reason": "r", "extra": 1 }),
                "Unexpected",
            ),
        ] {
            let error = parse(&args(bad.clone())).unwrap_err();
            assert!(
                format!("{error:?}").starts_with(expected),
                "{bad} gave {error:?}"
            );
            assert_eq!(crate::error::report(&error).kind, ErrorKind::InvalidRequest);
        }
    }

    #[test]
    fn a_request_names_a_files_folder_and_refuses_relative_paths() {
        let base = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(base.path()).unwrap();
        let home = base.join("home");
        let docs = home.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("a.txt"), "x").unwrap();
        let protected = Protected::with(vec![], Some(&home), &home.join(".agent206"));
        let file = docs.join("a.txt");
        assert_eq!(folder(file.to_str().unwrap(), &protected).unwrap(), docs);
        assert!(matches!(
            folder("docs", &protected),
            Err(FolderRequestError::Path)
        ));
        assert!(matches!(
            folder(home.to_str().unwrap(), &protected),
            Err(FolderRequestError::Folder(FolderError::TooBroad { .. }))
        ));
    }

    #[test]
    fn answers_become_grants_held_as_the_user_chose() {
        let thread = Id::new_v4();
        let asked = |agent: Option<&str>| FolderRequest {
            id: Id::new_v4(),
            call: String::new(),
            path: "/w".into(),
            write: true,
            reason: "because".into(),
            agent: agent.map(str::to_owned),
            helper: false,
            requested_at: 0,
        };
        let timed = grant(
            &asked(None),
            thread,
            false,
            FolderLifetime::For { seconds: 60 },
            100,
        );
        assert_eq!(timed.holder, FolderHolder::Conversation { id: thread });
        assert_eq!((timed.expires_at, timed.write), (Some(160), false));
        assert_eq!(timed.reason.as_deref(), Some("because"));
        assert_eq!(
            grant(
                &asked(Some("coder")),
                thread,
                true,
                FolderLifetime::Always,
                0
            )
            .holder,
            FolderHolder::Agent { id: "coder".into() }
        );
        let always = grant(&asked(None), thread, true, FolderLifetime::Always, 0);
        assert_eq!(
            (always.holder, always.expires_at),
            (FolderHolder::Conversations, None)
        );
    }
}
