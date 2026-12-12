//! A manager switching its agents' credential access (AUTH-097, AUTH-098):
//! it may disable or re-enable an agent's entries, with a reason, but never
//! add entries, raise levels, or re-enable an entry the user disabled. The
//! user's choice always wins. Pure rules; the vault applies them.
use serde::{Deserialize, Serialize};

use crate::{AgentEntry, EntryDisabler, MAX_DISABLE_REASON, valid_agent_id};

/// What one switch did to the entries it reached.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchOutcome {
    /// Credentials whose entry changed.
    pub changed: Vec<String>,
    /// Credentials whose entry already was as asked.
    pub unchanged: Vec<String>,
    /// Credentials whose entry the user disabled, which a manager leaves.
    pub kept_by_user: Vec<String>,
}

/// What a switch did to one entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switched {
    Changed,
    AlreadySo,
    KeptByUser,
}

/// Whether a manager's reason is within bounds: 1 to
/// [`MAX_DISABLE_REASON`] bytes, not only whitespace.
pub fn valid_reason(reason: &str) -> bool {
    !reason.trim().is_empty() && reason.len() <= MAX_DISABLE_REASON
}

/// Switch `entry` on or off for `manager`. An entry the user disabled stays
/// as it is, either way (AUTH-098); one a manager disabled may be enabled
/// by any manager of the agent. A disabled entry keeps the reason it was
/// first disabled for.
pub fn switch_entry(
    entry: &mut AgentEntry,
    manager: &str,
    enabled: bool,
    reason: &str,
) -> Switched {
    debug_assert!(valid_agent_id(manager) && valid_reason(reason));
    match (&entry.disabled, enabled) {
        (Some(EntryDisabler::User), _) => Switched::KeptByUser,
        (None, true) | (Some(EntryDisabler::Manager { .. }), false) => Switched::AlreadySo,
        (Some(EntryDisabler::Manager { .. }), true) => {
            entry.disabled = None;
            Switched::Changed
        }
        (None, false) => {
            entry.disabled = Some(EntryDisabler::Manager {
                agent: manager.to_owned(),
                reason: reason.to_owned(),
            });
            Switched::Changed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentLevel;

    #[test]
    fn a_manager_switches_entries_but_never_overrides_the_user() {
        let entry = |disabled| AgentEntry {
            level: AgentLevel::Lend,
            disabled,
        };
        let by_manager = Some(EntryDisabler::Manager {
            agent: "first".into(),
            reason: "paused".into(),
        });
        let mut on = entry(None);
        assert_eq!(
            switch_entry(&mut on, "lead", false, "why"),
            Switched::Changed
        );
        assert_eq!(
            on.disabled,
            Some(EntryDisabler::Manager {
                agent: "lead".into(),
                reason: "why".into()
            })
        );
        // The level never changes.
        assert_eq!(on.level, AgentLevel::Lend);
        let mut off = entry(by_manager.clone());
        assert_eq!(
            switch_entry(&mut off, "lead", false, "again"),
            Switched::AlreadySo
        );
        assert_eq!(off.disabled, by_manager);
        assert_eq!(
            switch_entry(&mut off, "lead", true, "back"),
            Switched::Changed
        );
        assert_eq!(off.disabled, None);
        assert_eq!(
            switch_entry(&mut off, "lead", true, "back"),
            Switched::AlreadySo
        );
        for enabled in [true, false] {
            let mut user = entry(Some(EntryDisabler::User));
            assert_eq!(
                switch_entry(&mut user, "lead", enabled, "x"),
                Switched::KeptByUser
            );
            assert_eq!(user.disabled, Some(EntryDisabler::User));
        }
        assert!(valid_reason("ticket paused"));
        assert!(!valid_reason(" \n"));
        assert!(!valid_reason(&"x".repeat(MAX_DISABLE_REASON + 1)));
    }
}
