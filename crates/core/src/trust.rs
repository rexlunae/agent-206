//! Workspace Trust (Restricted Mode) contracts (AUTH-039, D-31).
//!
//! Opening or adding a project whose canonical root path has not been
//! explicitly trusted by the user places that workspace in Restricted Mode:
//! project skills, workspace-defined lifecycle hooks, project-scoped MCP
//! servers, project instruction files and command execution (`Execute`) are
//! suppressed while read-only workspace inspection continues to work safely.
//!
//! Trust is keyed strictly by exact canonical directory path — never by
//! symbolic link alias, parent directory or project name — and is changed
//! only by the user's [`Command::SetWorkspaceTrust`](crate::Command::SetWorkspaceTrust)
//! command, never by `SaveSettings` or any agent tool (AUTH-004).
use crate::{Capability, Project};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Most workspace trust entries kept in gateway settings at once.
pub const MAX_TRUSTED_WORKSPACES: usize = 512;
/// Longest path accepted by [`Command::SetWorkspaceTrust`](crate::Command::SetWorkspaceTrust),
/// in bytes.
pub const MAX_PATH_BYTES: usize = 4096;
/// Longest optional note stored on a [`WorkspaceTrustRecord`], in characters.
pub const MAX_NOTE_CHARS: usize = 256;

/// One user decision in the gateway's workspace trust ledger (AUTH-039).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceTrustRecord {
    /// Whether this exact canonical workspace path is explicitly trusted.
    pub trusted: bool,
    /// Milliseconds since the Unix epoch when this entry was recorded or changed.
    pub updated_at_ms: i64,
    /// Optional user-provided note describing the trust decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Whether `canonical_path` has an explicit `trusted: true` record in `ledger`.
///
/// Exact match only: trust never transfers across parent/child directories,
/// symbolic links or other canonical paths (AUTH-039).
pub fn is_canonical_path_trusted(
    ledger: &BTreeMap<String, WorkspaceTrustRecord>,
    canonical_path: &str,
) -> bool {
    ledger
        .get(canonical_path)
        .is_some_and(|record| record.trusted)
}

/// Whether `project`'s recorded canonical root path is trusted in `ledger`.
///
/// Callers with filesystem access (the gateway runtime) must also verify on
/// disk that `project.root` still canonicalizes to itself and has not been
/// swapped for a symbolic link.
pub fn is_project_trusted(
    ledger: &BTreeMap<String, WorkspaceTrustRecord>,
    project: &Project,
) -> bool {
    is_canonical_path_trusted(ledger, &project.root)
}

/// Remove capabilities suppressed in Workspace Trust Restricted Mode (AUTH-039).
pub fn restrict_capabilities(capabilities: &mut BTreeSet<Capability>) {
    capabilities.remove(&Capability::Execute);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Id, Settings};

    #[test]
    fn trust_matches_only_exact_canonical_paths_and_respects_revocation() {
        let mut ledger = BTreeMap::new();
        ledger.insert(
            "/srv/work/repo".into(),
            WorkspaceTrustRecord {
                trusted: true,
                updated_at_ms: 1000,
                note: Some("reviewed".into()),
            },
        );
        ledger.insert(
            "/srv/work/revoked".into(),
            WorkspaceTrustRecord {
                trusted: false,
                updated_at_ms: 2000,
                note: None,
            },
        );

        assert!(is_canonical_path_trusted(&ledger, "/srv/work/repo"));
        assert!(!is_canonical_path_trusted(&ledger, "/srv/work/repo/sub"));
        assert!(!is_canonical_path_trusted(&ledger, "/srv/work"));
        assert!(!is_canonical_path_trusted(&ledger, "/srv/work/revoked"));
        assert!(!is_canonical_path_trusted(&ledger, "/srv/work/unknown"));

        let trusted_project = Project {
            id: Id::new_v4(),
            name: "repo".into(),
            root: "/srv/work/repo".into(),
            manager: Id::new_v4(),
        };
        let untrusted_project = Project {
            id: Id::new_v4(),
            name: "revoked".into(),
            root: "/srv/work/revoked".into(),
            manager: Id::new_v4(),
        };
        assert!(is_project_trusted(&ledger, &trusted_project));
        assert!(!is_project_trusted(&ledger, &untrusted_project));
    }

    #[test]
    fn restrict_capabilities_suppresses_execute_and_preserves_readonly_inspection() {
        let mut caps: BTreeSet<_> = [
            Capability::ReadWorkspace,
            Capability::GitRead,
            Capability::Execute,
            Capability::Web,
        ]
        .into();
        restrict_capabilities(&mut caps);
        assert!(!caps.contains(&Capability::Execute));
        assert!(caps.contains(&Capability::ReadWorkspace));
        assert!(caps.contains(&Capability::GitRead));
        assert!(caps.contains(&Capability::Web));
    }

    #[test]
    fn legacy_settings_without_trusted_workspaces_deserialize_as_empty_restricted() {
        let defaults = Settings::default();
        let encoded = toml::to_string(&defaults).unwrap();
        assert!(!encoded.contains("trusted_workspaces"));
        let decoded: Settings = toml::from_str(&encoded).unwrap();
        assert!(decoded.trusted_workspaces.is_empty());
    }
}
