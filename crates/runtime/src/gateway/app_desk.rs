//! The gateway as the app tools (`crate::app_tool`) reach it: the state as
//! it stands, and changes to the settings agents may change (APP-010).
use super::{Gateway, GatewayError};
use a206_core::{
    ErrorReport, Snapshot,
    app::{Guard, Setting},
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
    pub fn read<T>(&self, read: impl FnOnce(&Snapshot) -> T) -> Result<T, ErrorReport> {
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
    pub fn change(&self, setting: Setting, value: &Value) -> Result<Value, ErrorReport> {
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
    pub fn agent_exists(&self, id: &str) -> Result<bool, ErrorReport> {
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
}
