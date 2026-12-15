//! The gateway as the app tools (`crate::app_tool`) reach it: the state as
//! it stands, and changes to the settings agents may change (APP-010).
use super::{Gateway, GatewayError, Result};
use crate::store::Store;
use a206_core::{
    ErrorReport, EventKind, Id, Reply, Snapshot,
    app::{
        AppRequest, AppRequestState, ChangeRequest, Guard, MAX_OPEN_REQUESTS, MAX_SETTLED_REQUESTS,
        Setting, Settle,
    },
};
use serde_json::Value;

/// Longest line of why an agent's file cannot be used, in characters.
const MAX_REASON: usize = 240;

/// `text` with whatever it quotes ("…", '…' or `…`) left out, so a parser's
/// message names what is wrong without repeating the file's values.
fn unquoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut open: Option<char> = None;
    for c in text.chars() {
        match open {
            Some(quote) if c == quote => {
                out.push('…');
                out.push(c);
                open = None;
            }
            Some(_) => {}
            None => {
                out.push(c);
                if matches!(c, '"' | '\'' | '`') {
                    open = Some(c);
                }
            }
        }
    }
    if open.is_some() {
        out.push('…');
    }
    out
}

/// The state and settings the app tools read and change through.
#[derive(Clone)]
pub struct AppDesk {
    /// The gateway without its tool hosts, so holding it forms no cycle.
    base: Gateway,
}
impl Gateway {
    pub(crate) fn app_desk(&self) -> AppDesk {
        let mut base = self.clone();
        base.tool_hosts = Default::default();
        base.delegation = Default::default();
        AppDesk { base }
    }
}
impl AppDesk {
    /// Apply `read` to the current state.
    pub fn read<T>(
        &self,
        read: impl FnOnce(&Snapshot) -> T,
    ) -> std::result::Result<T, ErrorReport> {
        let store = self
            .base
            .lock()
            .map_err(|error| crate::error::report(&error))?;
        Ok(read(&store.state))
    }

    /// Change `setting` to `value` for an agent, and return its new value.
    /// Only an agent-guarded setting changes; the result is validated and
    /// saved exactly as a user's edit of the same settings would be, at the
    /// revision it was read from, so a concurrent edit is refused rather
    /// than overwritten.
    pub fn change(
        &self,
        setting: Setting,
        value: &Value,
    ) -> std::result::Result<Value, ErrorReport> {
        // `apply` refuses user-guarded settings too; the gateway checks
        // before reading anything.
        if setting.guard() != Guard::Agent {
            return Err(crate::error::report(&GatewayError::Denied(
                "only the user changes this setting",
            )));
        }
        // The copy keeps the revision it was read at.
        let settings = self
            .read(|state| {
                let mut settings = state.settings.clone();
                let listed = |key: &a206_core::ModelKey| state.model(key).is_some();
                setting
                    .apply(&mut settings, value, listed)
                    .map(|()| settings)
            })?
            .map_err(|error| crate::error::report(&error))?;
        self.base
            .save_settings(Box::new(settings))
            .map_err(|error| crate::error::report(&error))?;
        self.read(|state| setting.read(&state.settings))
    }

    /// Whether this gateway defines an agent named `id`; one whose file
    /// cannot be used still exists, and its page says why.
    pub fn agent_exists(&self, id: &str) -> std::result::Result<bool, ErrorReport> {
        let dir = self
            .base
            .state_dir(a206_core::agents::DIRECTORY)
            .map_err(|error| crate::error::report(&error))?;
        match crate::agents::find(&dir, id) {
            Ok(_) | Err(crate::agents::AgentError::Unusable(..)) => Ok(true),
            Err(crate::agents::AgentError::Unknown(_)) => Ok(false),
            Err(error) => Err(crate::error::report(&error)),
        }
    }

    /// The newest `limit` events of the Activity page that `shown` keeps,
    /// newest first: events left out do not take a place.
    pub fn activity(
        &self,
        limit: usize,
        shown: impl Fn(&EventKind) -> bool,
    ) -> std::result::Result<Vec<a206_core::Event>, ErrorReport> {
        let report = |error: GatewayError| crate::error::report(&error);
        let store = self.base.lock().map_err(report)?;
        let mut kept = Vec::with_capacity(limit);
        let mut before = None;
        while kept.len() < limit {
            let page = store
                .activity(before, a206_core::MAX_ACTIVITY)
                .map_err(|error| report(error.into()))?;
            before = page.events.last().map(|event| event.sequence);
            kept.extend(
                page.events
                    .into_iter()
                    .filter(|event| shown(&event.kind))
                    .take(limit - kept.len()),
            );
            if !page.more || before.is_none() {
                break;
            }
        }
        Ok(kept)
    }

    /// Every agent this gateway defines, and the files it could not read.
    pub fn agents(&self) -> std::result::Result<a206_core::Agents, ErrorReport> {
        let dir = self
            .base
            .state_dir(a206_core::agents::DIRECTORY)
            .map_err(|error| crate::error::report(&error))?;
        crate::agents::load(&dir).map_err(|error| crate::error::report(&error))
    }

    /// The agent `id` as its file defines it, or why its file cannot be
    /// used: each cause's first line, and for a TOML error its message
    /// without what it quotes, so nothing repeats the file's text (its
    /// personality or instructions).
    pub fn agent(
        &self,
        id: &str,
    ) -> std::result::Result<std::result::Result<a206_core::Agent, Vec<String>>, ErrorReport> {
        let dir = self
            .base
            .state_dir(a206_core::agents::DIRECTORY)
            .map_err(|error| crate::error::report(&error))?;
        match crate::agents::find(&dir, id) {
            Ok(agent) => Ok(Ok(agent)),
            Err(crate::agents::AgentError::Unusable(_, cause)) => {
                let mut reasons = Vec::new();
                let mut next: Option<&dyn std::error::Error> = Some(cause.as_ref());
                while let Some(error) = next {
                    // A TOML error's own text quotes the file; its message
                    // alone says what is wrong, with quoted values removed.
                    let text = match error.downcast_ref::<toml::de::Error>() {
                        Some(parse) => unquoted(parse.message()),
                        None => error.to_string(),
                    };
                    let line = text.lines().next().unwrap_or_default();
                    reasons.push(line.chars().take(MAX_REASON).collect());
                    next = error.source();
                }
                Ok(Err(reasons))
            }
            Err(error) => Err(crate::error::report(&error)),
        }
    }

    /// Keep `request`, made by tool call `call`, on `thread` until the user
    /// settles it (APP-022). Refused while the conversation already has
    /// [`MAX_OPEN_REQUESTS`] open.
    pub fn record(
        &self,
        thread: Id,
        call: &str,
        request: ChangeRequest,
    ) -> std::result::Result<Id, ErrorReport> {
        let report = |error: GatewayError| crate::error::report(&error);
        let mut store = self.base.lock().map_err(report)?;
        let state = store
            .thread_mut(thread)
            .map_err(|error| report(error.into()))?;
        let open = state
            .app_requests
            .iter()
            .filter(|r| r.state == AppRequestState::Open)
            .count();
        if open >= MAX_OPEN_REQUESTS {
            return Err(report(GatewayError::Conflict(
                "this conversation has 8 requests waiting for the user; wait until they settle one",
            )));
        }
        let id = Id::new_v4();
        state.app_requests.push(AppRequest {
            id,
            call: call.to_owned(),
            at: crate::provider::now(),
            request,
            state: AppRequestState::Open,
        });
        if let Err(error) = store.persist(Some(EventKind::AppRequested {
            thread,
            request: id,
        })) {
            if let Ok(state) = store.thread_mut(thread) {
                state.app_requests.retain(|r| r.id != id);
            }
            return Err(report(error.into()));
        }
        Ok(id)
    }
}

impl Gateway {
    /// Settle an agent's request for the user (APP-022, APP-023). Applying
    /// saves the proposed values through [`Gateway::save_settings`], at the
    /// revision they were applied to, and marks the request applied in the
    /// same transaction; a request with any value the gateway cannot apply,
    /// or with details in words, is refused whole.
    pub(super) fn settle_app_request(
        &self,
        thread: Id,
        request: Id,
        settle: Settle,
    ) -> Result<Reply> {
        let outcome = match settle {
            Settle::Apply => AppRequestState::Applied,
            Settle::Done => AppRequestState::Done,
            Settle::Dismiss => AppRequestState::Dismissed,
        };
        let event = EventKind::AppRequestSettled {
            thread,
            request,
            state: outcome,
        };
        if settle != Settle::Apply {
            let mut store = self.lock()?;
            open_request(&store, thread, request)?;
            settle_in(&mut store, thread, request, outcome);
            store.persist(Some(event))?;
            return Ok(Reply::Ok);
        }
        let settings = {
            let store = self.lock()?;
            let found = open_request(&store, thread, request)?;
            if !found.request.applies() {
                return Err(GatewayError::Denied(
                    "the app does not apply this request; make the change on the page and mark the request done",
                ));
            }
            let mut settings = store.state.settings.clone();
            let listed = |key: &a206_core::ModelKey| store.state.model(key).is_some();
            for (setting, value) in found.request.proposed() {
                setting.apply_for_user(&mut settings, &value, listed)?;
            }
            settings
        };
        // The request is checked again under the lock the settings are saved
        // under, and settled in their transaction: a request settled
        // meanwhile (say, dismissed in another window) applies nothing.
        self.save_settings_with(Box::new(settings), |store| {
            open_request(store, thread, request)?;
            Ok(move |store: &mut Store| {
                settle_in(store, thread, request, outcome);
                vec![event]
            })
        })
    }
}

/// The open request `request` of `thread`.
fn open_request(store: &Store, thread: Id, request: Id) -> Result<&AppRequest> {
    let found = store
        .state
        .thread(thread)
        .ok_or(GatewayError::NotFound("conversation"))?
        .app_requests
        .iter()
        .find(|r| r.id == request)
        .ok_or(GatewayError::NotFound("request"))?;
    if found.state != AppRequestState::Open {
        return Err(GatewayError::Conflict("this request is already settled"));
    }
    Ok(found)
}

/// Mark a checked open request settled and move it after every other, so
/// settled requests stay in the order they were settled; then keep only the
/// newest [`MAX_SETTLED_REQUESTS`] settled ones.
fn settle_in(store: &mut Store, thread: Id, request: Id, outcome: AppRequestState) {
    let Ok(state) = store.thread_mut(thread) else {
        return;
    };
    let Some(at) = state.app_requests.iter().position(|r| r.id == request) else {
        return;
    };
    let mut settled = state.app_requests.remove(at);
    settled.state = outcome;
    state.app_requests.push(settled);
    let count = state
        .app_requests
        .iter()
        .filter(|r| r.state != AppRequestState::Open)
        .count();
    let mut drop = count.saturating_sub(MAX_SETTLED_REQUESTS);
    state.app_requests.retain(|r| {
        if drop > 0 && r.state != AppRequestState::Open {
            drop -= 1;
            return false;
        }
        true
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::app::ChangeRequest;

    /// Events Activity leaves out do not take the place of older ones.
    #[test]
    fn left_out_events_take_no_place() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        {
            let mut store = gateway.lock().unwrap();
            store.persist(Some(EventKind::SettingsChanged)).unwrap();
            store
                .persist(Some(EventKind::GraphChanged {
                    owner: a206_core::graphs::GraphOwner::Gateway,
                    name: "hidden".into(),
                }))
                .unwrap();
        }
        let shown = |kind: &EventKind| !matches!(kind, EventKind::GraphChanged { .. });
        let kept = gateway.app_desk().activity(1, shown).unwrap();
        let kinds: Vec<_> = kept.into_iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [EventKind::SettingsChanged]);
    }

    /// APP-023: applying checks the request again under the lock the
    /// settings are saved under, so a request settled after Apply read it
    /// (say, dismissed in another window) applies nothing.
    #[test]
    fn a_request_settled_meanwhile_applies_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let thread = {
            let mut store = gateway.lock().unwrap();
            let created = a206_core::Thread::new("asking".into(), a206_core::Mode::Chat);
            let id = created.id;
            store.state.threads.push(created);
            store.persist(None).unwrap();
            id
        };
        let request = gateway
            .app_desk()
            .record(
                thread,
                "call",
                ChangeRequest {
                    place: "settings.general".into(),
                    id: None,
                    why: "why".into(),
                    changes: vec![],
                    details: Some("details".into()),
                },
            )
            .unwrap();
        let before = gateway.snapshot().unwrap().settings;
        let mut changed = before.clone();
        changed.default_tool_budget.rounds = before.default_tool_budget.rounds % 200 + 3;
        // Dismissed after Apply read it open, before the save.
        gateway
            .settle_app_request(thread, request, Settle::Dismiss)
            .unwrap();
        let refused = gateway.save_settings_with(Box::new(changed), |store| {
            open_request(store, thread, request)?;
            Ok(|_: &mut Store| Vec::new())
        });
        assert!(
            matches!(refused, Err(GatewayError::Conflict(_))),
            "{refused:?}"
        );
        let after = gateway.snapshot().unwrap();
        assert_eq!(after.settings, before);
        let states: Vec<_> = after
            .thread(thread)
            .unwrap()
            .app_requests
            .iter()
            .map(|r| r.state)
            .collect();
        assert_eq!(states, [AppRequestState::Dismissed]);
    }
}

#[cfg(test)]
mod quoting {
    use super::unquoted;

    #[test]
    fn quoted_values_are_left_out() {
        assert_eq!(
            unquoted("invalid type: string \"secret\", expected a sequence"),
            "invalid type: string \"…\", expected a sequence"
        );
        assert_eq!(
            unquoted("unknown field `pass`, expected one of `a`"),
            "unknown field `…`, expected one of `…`"
        );
        assert_eq!(unquoted("unclosed 'tail"), "unclosed '…");
    }
}
