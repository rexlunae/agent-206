//! Sealed environments' records, as the main vault holds them (ENV-010,
//! ENV-032). Only metadata travels: an environment's keys never leave the
//! broker in any of these types.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The longest name an environment may have, in characters (ENV-032).
pub const MAX_ENVIRONMENT_NAME: usize = 64;
/// The shortest and longest inactivity periods, in minutes (ENV-021).
pub const MIN_LOCK_MINUTES: u16 = 1;
pub const MAX_LOCK_MINUTES: u16 = 240;
/// The lock period a new environment starts with (ENV-021).
pub const DEFAULT_LOCK_MINUTES: u16 = 10;
/// How many environments one main vault may hold.
pub const MAX_ENVIRONMENTS: usize = 64;

/// The name of an environment's directory under the main profile (ENV-002):
/// the first 16 hex digits of its random id. Short, because Unix socket
/// paths inside it are limited (104 bytes on macOS); creation never gives
/// two environments the same name.
pub fn environment_directory(id: Uuid) -> String {
    let mut name = id.simple().to_string();
    name.truncate(16);
    name
}
/// Longest icon or colour name: both name entries of the app's own sets.
pub const MAX_LOOK_NAME: usize = 32;

/// What the user chooses for an environment (ENV-032, ENV-021).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentDraft {
    pub name: String,
    /// An icon name from the app's icon set.
    pub icon: String,
    /// An accent name from the theme's accent set.
    pub color: String,
    pub lock_minutes: u16,
}

/// One environment as the main vault lists it. Its directory is named by
/// `id` alone (ENV-002).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentRecord {
    pub id: Uuid,
    #[serde(flatten)]
    pub draft: EnvironmentDraft,
    /// Unix seconds.
    pub created: u64,
}

/// One environment with whether its own broker is running unlocked now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentState {
    #[serde(flatten)]
    pub record: EnvironmentRecord,
    pub unlocked: bool,
    /// While unlocked: seconds until it locks without further input
    /// (ENV-021, ENV-023). Brokers before version 39 leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locks_in: Option<u32>,
}

/// Why a draft was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum DraftDefect {
    #[error(
        "an environment's name must be 1 to {MAX_ENVIRONMENT_NAME} characters, without control characters"
    )]
    Name,
    #[error("the icon or colour is not a name from the app's sets")]
    Look,
    #[error("the lock period must be {MIN_LOCK_MINUTES} to {MAX_LOCK_MINUTES} minutes")]
    LockMinutes,
}

impl EnvironmentDraft {
    /// A draft with the default lock period.
    pub fn new(name: impl Into<String>, icon: impl Into<String>, color: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            icon: icon.into(),
            color: color.into(),
            lock_minutes: DEFAULT_LOCK_MINUTES,
        }
    }

    /// Checks the draft's shape. Names are compared for uniqueness by the
    /// vault, which knows the others ([`same_name`]).
    pub fn check(&self) -> Result<(), DraftDefect> {
        let name = self.name.trim();
        if name.is_empty()
            || name != self.name
            || self.name.chars().count() > MAX_ENVIRONMENT_NAME
            || self.name.chars().any(char::is_control)
        {
            return Err(DraftDefect::Name);
        }
        let look = |s: &str| {
            !s.is_empty()
                && s.len() <= MAX_LOOK_NAME
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        if !look(&self.icon) || !look(&self.color) {
            return Err(DraftDefect::Look);
        }
        if !(MIN_LOCK_MINUTES..=MAX_LOCK_MINUTES).contains(&self.lock_minutes) {
            return Err(DraftDefect::LockMinutes);
        }
        Ok(())
    }
}

/// Whether two environment names are the same to a person: case and
/// surrounding space do not tell environments apart (ENV-032).
pub fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_are_short_hex_from_the_id_alone() {
        let id = Uuid::parse_str("0123abcd-4567-89ef-0123-456789abcdef").unwrap();
        assert_eq!(environment_directory(id), "0123abcd456789ef");
        // A long macOS temp root still leaves the broker socket under 104
        // bytes: `<root>/env/<16>/vault/broker.sock`.
        let root = "/var/folders/7x/abcdefghijklmnopqrstuvwxyz12/T/.tmpABCDEF";
        let socket = format!("{root}/env/{}/vault/broker.sock", environment_directory(id));
        assert!(socket.len() < 104, "{}", socket.len());
    }

    fn draft() -> EnvironmentDraft {
        EnvironmentDraft::new("Research", "lock", "violet")
    }

    /// ENV-032, ENV-021: a draft's name, look and lock period are bounded.
    #[test]
    fn drafts_are_checked() {
        assert_eq!(draft().check(), Ok(()));
        for name in ["", " lead", "trail ", "tab\there", &"x".repeat(65)] {
            let d = EnvironmentDraft {
                name: name.into(),
                ..draft()
            };
            assert_eq!(d.check(), Err(DraftDefect::Name), "{name:?}");
        }
        let d = EnvironmentDraft {
            name: "x".repeat(64),
            ..draft()
        };
        assert_eq!(d.check(), Ok(()));
        for look in ["", "Upper", "with space", "a/b", &"a".repeat(33)] {
            let d = EnvironmentDraft {
                icon: look.into(),
                ..draft()
            };
            assert_eq!(d.check(), Err(DraftDefect::Look), "{look:?}");
            let d = EnvironmentDraft {
                color: look.into(),
                ..draft()
            };
            assert_eq!(d.check(), Err(DraftDefect::Look), "{look:?}");
        }
        for minutes in [0, 241] {
            let d = EnvironmentDraft {
                lock_minutes: minutes,
                ..draft()
            };
            assert_eq!(d.check(), Err(DraftDefect::LockMinutes));
        }
        for minutes in [1, 240] {
            let d = EnvironmentDraft {
                lock_minutes: minutes,
                ..draft()
            };
            assert_eq!(d.check(), Ok(()));
        }
    }

    #[test]
    fn names_compare_without_case() {
        assert!(same_name("Research", "research"));
        assert!(!same_name("Research", "Research 2"));
    }

    /// The record's wire form keeps the draft's fields at the top level.
    #[test]
    fn record_round_trips() {
        let record = EnvironmentRecord {
            id: Uuid::new_v4(),
            draft: draft(),
            created: 7,
        };
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["name"], "Research");
        assert_eq!(
            serde_json::from_value::<EnvironmentRecord>(json).unwrap(),
            record
        );
    }
}
