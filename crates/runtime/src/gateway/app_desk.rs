//! The gateway as the app tools (`crate::app_tool`) reach it: the state as
//! it stands, and changes to the settings agents may change (APP-010).
use super::{Gateway, GatewayError, Result};
use a206_core::{
    ErrorReport, EventKind, Id, Reply, Snapshot,
    app::{
        AppRequest, AppRequestState, ChangeRequest, Guard, MAX_OPEN_REQUESTS, MAX_SETTLED_REQUESTS,
        Setting, Settle,
    },
};
use serde_json::Value;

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

    /// Keep `request`, made by tool call `call`, on `thread` until the user
    /// settles it (APP-034). Refused while the conversation already has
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
    /// Settle an agent's request for the user (APP-034, APP-035). Applying
    /// saves the proposed values through [`Gateway::save_settings`], at the
    /// revision they were applied to, then marks the request applied; a
    /// request with any value the gateway cannot apply is refused whole.
    pub(super) fn settle_app_request(
        &self,
        thread: Id,
        request: Id,
        settle: Settle,
    ) -> Result<Reply> {
        let pending = {
            let store = self.lock()?;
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
            match settle {
                Settle::Apply => {
                    if !found.request.applies() {
                        return Err(GatewayError::Denied(
                            "the app does not apply these values; make the change on the page and mark the request done",
                        ));
                    }
                    let mut settings = store.state.settings.clone();
                    let listed = |key: &a206_core::ModelKey| store.state.model(key).is_some();
                    for (setting, value) in found.request.proposed() {
                        setting.apply_for_user(&mut settings, &value, listed)?;
                    }
                    Some(settings)
                }
                Settle::Done | Settle::Dismiss => None,
            }
        };
        if let Some(settings) = pending {
            self.save_settings(Box::new(settings))?;
        }
        let outcome = match settle {
            Settle::Apply => AppRequestState::Applied,
            Settle::Done => AppRequestState::Done,
            Settle::Dismiss => AppRequestState::Dismissed,
        };
        let mut store = self.lock()?;
        let state = store.thread_mut(thread)?;
        let Some(found) = state.app_requests.iter_mut().find(|r| r.id == request) else {
            return Err(GatewayError::NotFound("request"));
        };
        if found.state != AppRequestState::Open {
            return Err(GatewayError::Conflict("this request is already settled"));
        }
        found.state = outcome;
        // Keep every open request and the newest settled ones.
        let settled = state
            .app_requests
            .iter()
            .filter(|r| r.state != AppRequestState::Open)
            .count();
        let mut drop = settled.saturating_sub(MAX_SETTLED_REQUESTS);
        state.app_requests.retain(|r| {
            if drop > 0 && r.state != AppRequestState::Open {
                drop -= 1;
                return false;
            }
            true
        });
        store.persist(Some(EventKind::AppRequestSettled {
            thread,
            request,
            state: outcome,
        }))?;
        Ok(Reply::Ok)
    }
}
