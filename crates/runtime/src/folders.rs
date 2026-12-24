//! Folders the user lets agents use outside a project (FILE-001..FILE-042).
//!
//! Grants live in the settings, changed only by the user's own grant,
//! answer and revoke commands. File tools reach a granted folder by an
//! absolute path below it; the extension host opens the folder with cap-std,
//! so `..` and symbolic links that leave it are refused like in a project.
use a206_core::{
    ErrorKind, Id, Snapshot,
    folders::{FolderAccess, FolderGrant, FolderHolder},
};
use std::path::{Component, Path, PathBuf};

/// Why a folder cannot be granted or asked for.
#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error("give an absolute path, or one starting with `~/`")]
    NotAbsolute,
    #[error("the path may not contain `..`")]
    Parent,
    #[error("{path} does not exist or cannot be read")]
    Missing {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is not a directory")]
    NotDirectory { path: PathBuf },
    #[error(
        "{path} holds Agent 206's own data or credentials (such as ~/.ssh); grant a folder that does not"
    )]
    Protected { path: PathBuf },
    #[error(
        "{path} contains your home folder or Agent 206's own data; grant a folder inside it instead"
    )]
    TooBroad { path: PathBuf },
    #[error(
        "at most {} folder grants can be kept; revoke one first",
        a206_core::folders::MAX_GRANTS
    )]
    TooMany,
    #[error("a timed grant lasts from 1 minute to 30 days")]
    Duration,
    #[error("no folder grant has that id")]
    NotFound,
    #[error("no conversation has that id")]
    NoConversation,
}
impl crate::error::Classified for FolderError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::NotAbsolute
            | Self::Parent
            | Self::NotDirectory { .. }
            | Self::TooBroad { .. }
            | Self::Duration => ErrorKind::InvalidRequest,
            Self::Missing { .. } | Self::NotFound | Self::NoConversation => ErrorKind::NotFound,
            Self::Protected { .. } => ErrorKind::PermissionDenied,
            Self::TooMany => ErrorKind::Conflict,
        })
    }
}

/// What a grant may never cover: the user's credential folders
/// ([`a206_sandbox::hidden_home_paths`]) and the gateway's own data, and
/// what a grant may never contain: the home folder and that data.
#[derive(Debug, Clone)]
pub(crate) struct Protected {
    hidden: Vec<PathBuf>,
    broad: Vec<PathBuf>,
}
impl Protected {
    pub(crate) fn new(state_root: &Path) -> Self {
        Self::with(
            a206_sandbox::hidden_home_paths(),
            home().as_deref(),
            state_root,
        )
    }
    pub(crate) fn with(hidden: Vec<PathBuf>, home: Option<&Path>, state_root: &Path) -> Self {
        let state = resolve(state_root);
        Self {
            hidden: hidden
                .iter()
                .map(|path| resolve(path))
                .chain([state.clone()])
                .collect(),
            broad: home.into_iter().map(resolve).chain([state]).collect(),
        }
    }
    /// `path` canonical, checked to be a directory a grant may cover.
    pub(crate) fn folder(&self, path: &Path) -> Result<PathBuf, FolderError> {
        let resolved = std::fs::canonicalize(path).map_err(|source| FolderError::Missing {
            path: path.to_owned(),
            source,
        })?;
        if !resolved.is_dir() {
            return Err(FolderError::NotDirectory { path: resolved });
        }
        let proc = Path::new("/proc");
        let protected = || self.hidden.iter().map(PathBuf::as_path).chain([proc]);
        if protected().any(|inner| resolved.starts_with(inner)) {
            return Err(FolderError::Protected { path: resolved });
        }
        if self.broad.iter().any(|inner| inner.starts_with(&resolved)) {
            return Err(FolderError::TooBroad { path: resolved });
        }
        // A folder holding a credential folder, like `~/.config` holding
        // `~/.config/gcloud`, would open it too.
        if protected().any(|inner| inner.starts_with(&resolved)) {
            return Err(FolderError::Protected { path: resolved });
        }
        Ok(resolved)
    }
}

/// `path` with its longest existing ancestor resolved, so a protected path
/// that does not exist yet still compares with canonical folders.
fn resolve(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(found) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(found, |path, part| path.join(part));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                at = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// The user's home folder, canonical, so `~/` names the same folder a grant
/// was checked against even when `HOME` goes through a symbolic link.
pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| resolve(Path::new(&home)))
}

/// An absolute path, or one starting with `~`, as a lexically clean absolute
/// path; `None` for a relative path, which names a project file.
pub(crate) fn absolute(path: &str, home: Option<&Path>) -> Option<Result<PathBuf, FolderError>> {
    let expanded = if path == "~" {
        home?.to_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home?.join(rest)
    } else if path.starts_with('/') {
        PathBuf::from(path)
    } else {
        return None;
    };
    let mut clean = PathBuf::new();
    for component in expanded.components() {
        match component {
            Component::ParentDir => return Some(Err(FolderError::Parent)),
            Component::CurDir => {}
            other => clean.push(other),
        }
    }
    Some(Ok(clean))
}

/// Whether every folder access in `initial` is still covered by `current`.
pub(crate) fn covered(initial: &[FolderAccess], current: &[FolderAccess]) -> bool {
    initial.iter().all(|held| {
        current
            .iter()
            .any(|now| held.path.starts_with(&now.path) && (!held.write || now.write))
    })
}

/// Future transitions of merged folder access for conversation `thread` as
/// active timed grants expire. Computed purely from `state` without probing
/// the host filesystem so command sandboxes can compute the exact deadline for
/// the folders they actually mount (preventing both unmounted-grant kills and
/// missed deadlines on folders that reappear before startup).
pub(crate) fn expiry_schedule(
    state: &Snapshot,
    thread: Id,
    now: u64,
) -> Vec<crate::tools::FolderExpiry> {
    let Some(found) = state.thread(thread) else {
        return vec![];
    };
    let agent = found.agent.as_ref().map(|agent| agent.id.as_str());
    let chat = found.chat.is_some();
    let mut prev = a206_core::folders::accessible(
        &state.settings.folder_grants,
        thread,
        found.parent,
        agent,
        chat,
        now,
    );
    if prev.is_empty() {
        return vec![];
    }
    let candidates: std::collections::BTreeSet<u64> = state
        .settings
        .folder_grants
        .iter()
        .filter_map(|grant| grant.expires_at)
        .filter(|at| *at > now)
        .collect();
    let mut schedule = Vec::new();
    for at in candidates {
        let later = a206_core::folders::accessible(
            &state.settings.folder_grants,
            thread,
            found.parent,
            agent,
            chat,
            at,
        );
        if later != prev {
            schedule.push(crate::tools::FolderExpiry {
                at,
                remaining: later.clone(),
            });
            prev = later;
        }
    }
    schedule
}

/// The earliest timestamp in `expiries` at which any folder actually `mounted`
/// in a command sandbox loses access or write permission. Only entries whose
/// path is actually mounted may cover a mounted folder, so an excluded lasting
/// ancestor (protected, replacement symlink, or project bypass) never hides
/// the expiry of a mounted timed child.
pub(crate) fn expiry_for_mounted(
    mounted: &[(PathBuf, bool)],
    expiries: &[crate::tools::FolderExpiry],
) -> Option<u64> {
    if mounted.is_empty() {
        return None;
    }
    let initial: Vec<FolderAccess> = mounted
        .iter()
        .map(|(path, write)| FolderAccess {
            path: path.clone(),
            write: *write,
        })
        .collect();
    expiries.iter().find_map(|expiry| {
        let later_mounted: Vec<FolderAccess> = expiry
            .remaining
            .iter()
            .filter(|access| mounted.iter().any(|(path, _)| path == &access.path))
            .cloned()
            .collect();
        (!covered(&initial, &later_mounted)).then_some(expiry.at)
    })
}

/// The folders conversation `thread` may use now; none once it is gone.
pub(crate) fn current(state: &Snapshot, thread: Id, now: u64) -> Vec<FolderAccess> {
    let Some(found) = state.thread(thread) else {
        return vec![];
    };
    a206_core::folders::accessible(
        &state.settings.folder_grants,
        thread,
        found.parent,
        found.agent.as_ref().map(|agent| agent.id.as_str()),
        found.chat.is_some(),
        now,
    )
}

/// Most folders [`note`] names.
const NOTE_FOLDERS: usize = 32;

/// A note for the system prompt naming the folders outside the project the
/// conversation may use, so the model knows its file tools reach them.
/// Empty when it holds none. Only the user's own paths are included.
pub(crate) fn note(folders: &[FolderAccess]) -> String {
    if folders.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = folders
        .iter()
        .take(NOTE_FOLDERS)
        .map(|folder| {
            let access = if folder.write {
                "read and write"
            } else {
                "read only"
            };
            format!("- {} ({access})", folder.path.display())
        })
        .collect();
    if folders.len() > NOTE_FOLDERS {
        lines.push(format!("- and {} more", folders.len() - NOTE_FOLDERS));
    }
    format!(
        "\n\nFolders outside the project the user lets you use; give the file tools absolute paths below them, and ask with `request_folder_access` for any other:\n{}",
        lines.join("\n")
    )
}

/// Drop grants that expired or whose conversation is gone.
pub(crate) fn prune(state: &mut Snapshot, now: u64) {
    let threads: std::collections::BTreeSet<Id> = state.threads.iter().map(|t| t.id).collect();
    state.settings.folder_grants.retain(|grant| {
        grant.current(now)
            && match &grant.holder {
                FolderHolder::Conversation { id } => threads.contains(id),
                FolderHolder::Agent { .. } | FolderHolder::Conversations => true,
            }
    });
}

/// A grant held by conversation `thread` alone, as a "this conversation"
/// answer gives (or, with `expires_at`, a timed one). Store it with [`add`]
/// under the state lock, after checking `path` with [`Protected::folder`].
pub(crate) fn for_conversation(
    thread: Id,
    path: PathBuf,
    write: bool,
    expires_at: Option<u64>,
    reason: Option<String>,
    at: u64,
) -> FolderGrant {
    FolderGrant {
        id: Id::new_v4(),
        path,
        write,
        holder: FolderHolder::Conversation { id: thread },
        expires_at,
        reason,
        granted_at: at,
    }
}

/// Add `grant`, replacing one with the same path and holder. Refused past
/// [`a206_core::folders::MAX_GRANTS`].
pub(crate) fn add(state: &mut Snapshot, grant: FolderGrant, now: u64) -> Result<(), FolderError> {
    prune(state, now);
    let grants = &mut state.settings.folder_grants;
    grants.retain(|g| !(g.path == grant.path && g.holder == grant.holder));
    if grants.len() >= a206_core::folders::MAX_GRANTS {
        return Err(FolderError::TooMany);
    }
    grants.push(grant);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_never_cover_credentials_or_gateway_data_nor_contain_home() {
        let base = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(base.path()).unwrap();
        let home = base.join("home");
        let state = home.join(".agent206");
        let ssh = home.join(".ssh");
        let docs = home.join("docs");
        let config = home.join(".config");
        for dir in [&state, &ssh, &docs, &config] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let file = docs.join("note.txt");
        std::fs::write(&file, "x").unwrap();
        // `.config/gcloud` does not exist yet: its parent still holds it.
        let protected = Protected::with(
            vec![ssh.clone(), config.join("gcloud")],
            Some(&home),
            &state,
        );
        assert_eq!(protected.folder(&docs).unwrap(), docs);
        for (path, expected) in [
            (&home, "TooBroad"),
            (&base, "TooBroad"),
            (&state, "Protected"),
            (&state.join("."), "Protected"),
            (&ssh, "Protected"),
            (&config, "Protected"),
            (&file, "NotDirectory"),
            (&docs.join("missing"), "Missing"),
        ] {
            let error = protected.folder(path).unwrap_err();
            assert!(
                format!("{error:?}").starts_with(expected),
                "{path:?} gave {error:?}"
            );
        }
        #[cfg(unix)]
        {
            let link = docs.join("keys");
            std::os::unix::fs::symlink(&ssh, &link).unwrap();
            assert!(matches!(
                protected.folder(&link),
                Err(FolderError::Protected { .. })
            ));
        }
    }

    #[test]
    fn absolute_paths_expand_home_and_refuse_parents() {
        let home = Path::new("/home/u");
        assert!(absolute("notes.txt", Some(home)).is_none());
        assert_eq!(
            absolute("~/a/./b", Some(home)).unwrap().unwrap(),
            Path::new("/home/u/a/b")
        );
        assert!(matches!(
            absolute("/home/u/a/../.ssh", Some(home)),
            Some(Err(FolderError::Parent))
        ));
    }

    #[test]
    fn expiry_schedule_and_mounted_deadline_match_effective_mounts() {
        use a206_core::{Mode, Thread};
        let dir = tempfile::tempdir().unwrap();
        let mut state = crate::gateway::Gateway::open(dir.path())
            .unwrap()
            .snapshot()
            .unwrap();
        let parent = Thread::new("Parent".into(), Mode::Code);
        let parent_id = parent.id;
        let mut helper = Thread::new("Helper".into(), Mode::Code);
        helper.parent = Some(parent_id);
        let helper_id = helper.id;
        state.threads.push(parent);
        state.threads.push(helper);

        let now = 1_000;
        let grant =
            |path: &str, write: bool, holder: FolderHolder, expires_at: Option<u64>| FolderGrant {
                id: Id::new_v4(),
                path: path.into(),
                write,
                holder,
                expires_at,
                reason: None,
                granted_at: now,
            };

        // Permanent writable parent + timed read-only child -> no effective expiry.
        state.settings.folder_grants = vec![
            grant(
                "/srv/data",
                true,
                FolderHolder::Conversation { id: parent_id },
                None,
            ),
            grant(
                "/srv/data/archive",
                false,
                FolderHolder::Conversation { id: parent_id },
                Some(now + 60),
            ),
        ];
        let sched = expiry_schedule(&state, parent_id, now);
        assert_eq!(
            expiry_for_mounted(
                &[
                    (PathBuf::from("/srv/data"), true),
                    (PathBuf::from("/srv/data/archive"), false),
                ],
                &sched
            ),
            None
        );

        // Parent's timed grant + helper's permanent grant -> helper has no expiry.
        state.settings.folder_grants = vec![
            grant(
                "/srv/parent",
                false,
                FolderHolder::Conversation { id: parent_id },
                Some(now + 60),
            ),
            grant(
                "/srv/helper",
                false,
                FolderHolder::Conversation { id: helper_id },
                None,
            ),
        ];
        let helper_sched = expiry_schedule(&state, helper_id, now);
        assert_eq!(
            expiry_for_mounted(&[(PathBuf::from("/srv/helper"), false)], &helper_sched),
            None
        );
        let parent_sched = expiry_schedule(&state, parent_id, now);
        assert_eq!(
            expiry_for_mounted(&[(PathBuf::from("/srv/parent"), false)], &parent_sched),
            Some(now + 60)
        );

        // Permanent read-only + timed write on the same path -> expires when write drops.
        state.settings.folder_grants = vec![
            grant(
                "/srv/data",
                false,
                FolderHolder::Conversation { id: parent_id },
                None,
            ),
            grant(
                "/srv/data",
                true,
                FolderHolder::Conversation { id: parent_id },
                Some(now + 120),
            ),
        ];
        let sched = expiry_schedule(&state, parent_id, now);
        assert_eq!(
            expiry_for_mounted(&[(PathBuf::from("/srv/data"), true)], &sched),
            Some(now + 120)
        );

        // Excluded lasting ancestor around the project must not mask a mounted
        // timed folder outside the project when only the dataset is mounted.
        state.settings.folder_grants = vec![
            grant(
                "/work",
                false,
                FolderHolder::Conversation { id: parent_id },
                None,
            ),
            grant(
                "/work/datasets",
                false,
                FolderHolder::Conversation { id: parent_id },
                Some(now + 90),
            ),
        ];
        let sched = expiry_schedule(&state, parent_id, now);
        assert_eq!(
            expiry_for_mounted(&[(PathBuf::from("/work/datasets"), false)], &sched),
            Some(now + 90)
        );
        assert_eq!(
            expiry_for_mounted(
                &[
                    (PathBuf::from("/work"), false),
                    (PathBuf::from("/work/datasets"), false),
                ],
                &sched
            ),
            None
        );

        // Mixed holders on the same ancestor: permanent standing write + timed
        // conversation read. When the sandbox skips `/work` (read-only project),
        // the timed read must NOT stop the command.
        state.settings.folder_grants = vec![
            grant("/work", true, FolderHolder::Conversations, None),
            grant(
                "/work",
                false,
                FolderHolder::Conversation { id: parent_id },
                Some(now + 50),
            ),
        ];
        let sched = expiry_schedule(&state, parent_id, now);
        assert_eq!(expiry_for_mounted(&[], &sched), None);
        assert_eq!(
            expiry_for_mounted(&[(PathBuf::from("/work"), true)], &sched),
            None
        );

        // Temporarily unavailable timed folder keeps its expiry in the schedule,
        // so mounting it once it returns still enforces the deadline.
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let transient_dir = root.join("transient");
        state.settings.folder_grants = vec![FolderGrant {
            id: Id::new_v4(),
            path: transient_dir.clone(),
            write: false,
            holder: FolderHolder::Conversation { id: parent_id },
            expires_at: Some(now + 75),
            reason: None,
            granted_at: now,
        }];
        let sched = expiry_schedule(&state, parent_id, now);
        assert_eq!(expiry_for_mounted(&[], &sched), None);
        assert_eq!(
            expiry_for_mounted(&[(transient_dir, false)], &sched),
            Some(now + 75)
        );

        // Excluded protected lasting ancestor does not mask a mounted timed child.
        let parent_dir = root.join("parent");
        let datasets_dir = parent_dir.join("datasets");
        state.settings.folder_grants = vec![
            FolderGrant {
                id: Id::new_v4(),
                path: parent_dir,
                write: false,
                holder: FolderHolder::Conversation { id: parent_id },
                expires_at: None,
                reason: None,
                granted_at: now,
            },
            FolderGrant {
                id: Id::new_v4(),
                path: datasets_dir.clone(),
                write: false,
                holder: FolderHolder::Conversation { id: parent_id },
                expires_at: Some(now + 75),
                reason: None,
                granted_at: now,
            },
        ];
        let sched = expiry_schedule(&state, parent_id, now);
        assert_eq!(
            expiry_for_mounted(&[(datasets_dir, false)], &sched),
            Some(now + 75)
        );
    }
}
