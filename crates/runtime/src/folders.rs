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
        let resolve = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let state = resolve(state_root);
        Self {
            hidden: hidden
                .iter()
                .map(|p| resolve(p))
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
        if resolved.starts_with(proc)
            || proc.starts_with(&resolved)
            || self
                .hidden
                .iter()
                .any(|hidden| resolved.starts_with(hidden))
        {
            return Err(FolderError::Protected { path: resolved });
        }
        if self.broad.iter().any(|inner| inner.starts_with(&resolved)) {
            return Err(FolderError::TooBroad { path: resolved });
        }
        Ok(resolved)
    }
}

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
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

/// The granted folder holding `path` (absolute, clean) that allows `write`
/// when needed, nearest first, with `path` relative to it.
pub(crate) fn within(
    folders: &[FolderAccess],
    path: &Path,
    write: bool,
) -> Option<(PathBuf, String)> {
    folders
        .iter()
        .filter(|folder| folder.write || !write)
        .filter_map(|folder| {
            let rest = path.strip_prefix(&folder.path).ok()?;
            Some((folder.path.clone(), rest.to_str()?.to_owned()))
        })
        .max_by_key(|(root, _)| root.components().count())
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
        for dir in [&state, &ssh, &docs] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let file = docs.join("note.txt");
        std::fs::write(&file, "x").unwrap();
        let protected = Protected::with(vec![ssh.clone()], Some(&home), &state);
        assert_eq!(protected.folder(&docs).unwrap(), docs);
        for (path, expected) in [
            (&home, "TooBroad"),
            (&base, "TooBroad"),
            (&state, "Protected"),
            (&state.join("."), "Protected"),
            (&ssh, "Protected"),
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
    fn absolute_paths_resolve_to_the_nearest_granted_folder() {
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
        let folders = [
            FolderAccess {
                path: "/home/u/a".into(),
                write: true,
            },
            FolderAccess {
                path: "/home/u/a/b".into(),
                write: false,
            },
        ];
        let path = Path::new("/home/u/a/b/c.txt");
        assert_eq!(
            within(&folders, path, false).unwrap(),
            ("/home/u/a/b".into(), "c.txt".into())
        );
        assert_eq!(
            within(&folders, path, true).unwrap(),
            ("/home/u/a".into(), "b/c.txt".into()),
            "a write goes through the folder that allows it"
        );
        assert!(within(&folders, Path::new("/home/u/ab"), false).is_none());
        assert_eq!(
            within(&folders, Path::new("/home/u/a"), false).unwrap(),
            ("/home/u/a".into(), String::new())
        );
    }
}
