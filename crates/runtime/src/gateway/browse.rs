//! Folders on the gateway host for a folder picker, and the folder a new
//! project's workspace is made in. Listing is read-only and leaves out the
//! folders no project may be in: the gateway's state, credential stores and
//! `/proc`.
use super::{Gateway, Result};
use a206_core::{
    ErrorKind,
    browse::{FolderEntry, FolderListing},
};
use std::path::{Component, Path, PathBuf};

/// The most folders one listing carries; a picker is no place for more.
const MOST_ENTRIES: usize = 5_000;

/// Why a folder could not be listed, made or used as a workspace.
#[derive(Debug, thiserror::Error)]
pub enum BrowseError {
    #[error("{} is not an absolute path", path.display())]
    NotAbsolute { path: PathBuf },
    #[error("{} is missing or cannot be read", path.display())]
    Unreadable {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} is not a folder", path.display())]
    NotFolder { path: PathBuf },
    #[error("{} holds gateway or credential state, or private system state", path.display())]
    Protected { path: PathBuf },
    #[error("a folder name must not be empty, `.` or `..`, or contain `/`, `\\` or NUL")]
    BadName,
    #[error("{} already exists", path.display())]
    Exists { path: PathBuf },
    #[error("{} could not be made", path.display())]
    Create {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}
impl crate::error::Classified for BrowseError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::NotAbsolute { .. } | Self::NotFolder { .. } | Self::BadName => {
                ErrorKind::InvalidRequest
            }
            Self::Protected { .. } => ErrorKind::PermissionDenied,
            Self::Exists { .. } => ErrorKind::Conflict,
            // Missing and unreadable folders need different recovery.
            Self::Unreadable { .. } | Self::Create { .. } => return None,
        })
    }
}

/// `path` with its deepest existing ancestor canonical and the missing rest
/// appended, so a folder that does not exist yet compares like one that does
/// (a missing `Library/Keychains` under a linked `Library`, say).
fn resolve(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(resolved) = std::fs::canonicalize(existing) {
            return rest
                .iter()
                .rev()
                .fold(resolved, |path, name| path.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// The folders no picker shows and no workspace may be inside.
pub(crate) struct Fence {
    protected: Vec<PathBuf>,
    home: Option<PathBuf>,
}
impl Fence {
    /// The fence of a gateway keeping its state in `state_root`, for a user
    /// whose home folder is `home`.
    pub(crate) fn new(state_root: &Path, home: Option<PathBuf>) -> Self {
        let mut protected: Vec<PathBuf> = a206_sandbox::hidden_home_paths();
        protected.push(state_root.to_owned());
        protected.push(PathBuf::from("/proc"));
        let protected = protected.iter().map(|path| resolve(path)).collect();
        Self {
            protected,
            home: home.map(|home| resolve(&home)),
        }
    }

    /// Whether the canonical `path` is inside a protected folder.
    fn guards(&self, path: &Path) -> bool {
        self.protected.iter().any(|inner| path.starts_with(inner))
    }

    /// `text` as a path, with a leading `~` meaning home.
    fn expand(&self, text: &str) -> PathBuf {
        match (text.strip_prefix('~'), &self.home) {
            (Some(""), Some(home)) => home.clone(),
            (Some(rest), Some(home)) if rest.starts_with('/') => {
                home.join(rest.trim_start_matches('/'))
            }
            _ => PathBuf::from(text),
        }
    }

    /// `text` as an absolute path, with a leading `~` meaning home.
    fn absolute(&self, text: &str) -> Result<PathBuf, BrowseError> {
        let path = self.expand(text);
        if path.is_absolute() {
            Ok(path)
        } else {
            Err(BrowseError::NotAbsolute { path })
        }
    }

    /// The canonical folder `text` names, unless it is protected.
    fn folder(&self, text: &str) -> Result<PathBuf, BrowseError> {
        self.folder_at(self.absolute(text)?)
    }

    /// The canonical folder `path` names, unless it is protected.
    fn folder_at(&self, path: PathBuf) -> Result<PathBuf, BrowseError> {
        let resolved = std::fs::canonicalize(&path).map_err(|source| BrowseError::Unreadable {
            path: path.clone(),
            source,
        })?;
        if !resolved.is_dir() {
            return Err(BrowseError::NotFolder { path });
        }
        if self.guards(&resolved) {
            return Err(BrowseError::Protected { path });
        }
        Ok(resolved)
    }

    /// The folders inside `path`, or inside home when `path` is `None`.
    pub(crate) fn list(&self, path: Option<&str>) -> Result<FolderListing, BrowseError> {
        let folder = match (path.filter(|p| !p.trim().is_empty()), &self.home) {
            (Some(path), _) => self.folder(path)?,
            (None, Some(home)) => self.folder_at(home.clone())?,
            (None, None) => self.folder_at(PathBuf::from("/"))?,
        };
        self.listing(folder)
    }

    /// The folders inside the canonical, unprotected `folder`.
    fn listing(&self, folder: PathBuf) -> Result<FolderListing, BrowseError> {
        let unreadable = |source| BrowseError::Unreadable {
            path: folder.clone(),
            source,
        };
        let mut entries = Vec::new();
        let mut truncated = false;
        for entry in std::fs::read_dir(&folder).map_err(unreadable)? {
            // One entry that vanished or cannot be read does not hide the rest.
            let Ok(entry) = entry else { continue };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let path = entry.path();
            // Follows links, so a link to a folder is shown as one.
            if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            if std::fs::canonicalize(&path).is_ok_and(|resolved| self.guards(&resolved)) {
                continue;
            }
            if entries.len() == MOST_ENTRIES {
                truncated = true;
                break;
            }
            entries.push(FolderEntry {
                hidden: name.starts_with('.'),
                name,
            });
        }
        entries.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(FolderListing {
            path: folder.to_string_lossy().into_owned(),
            parent: folder.parent().map(|p| p.to_string_lossy().into_owned()),
            home: self.home.as_ref().map(|h| h.to_string_lossy().into_owned()),
            entries,
            truncated,
        })
    }

    /// Make the folder `name` inside `parent` and list it.
    pub(crate) fn create(&self, parent: &str, name: &str) -> Result<FolderListing, BrowseError> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
            return Err(BrowseError::BadName);
        }
        let path = self.folder(parent)?.join(name);
        // A name like `.ssh` in home names a protected folder before it exists.
        if self.guards(&path) {
            return Err(BrowseError::Protected { path });
        }
        match std::fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(BrowseError::Exists { path });
            }
            Err(source) => return Err(BrowseError::Create { path, source }),
        }
        self.listing(self.folder_at(path)?)
    }

    /// The canonical workspace folder `text` names. With `create`, a folder
    /// that is missing is made first, with its missing parents; nothing is
    /// made inside a protected folder.
    /// Without `create`, a relative path still resolves from the gateway's
    /// working directory, as it always has for existing folders.
    pub(crate) fn workspace(&self, text: &str, create: bool) -> Result<PathBuf, BrowseError> {
        if !create {
            return self.folder_at(self.expand(text));
        }
        let path = self.absolute(text)?;
        if std::fs::symlink_metadata(&path).is_err() {
            // The deepest folder that exists decides where the rest goes.
            let mut existing = path.as_path();
            let mut rest = Vec::new();
            while std::fs::symlink_metadata(existing).is_err() {
                let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                    break;
                };
                rest.push(name.to_owned());
                existing = parent;
            }
            if Path::new(&path)
                .components()
                .any(|part| matches!(part, Component::ParentDir))
            {
                return Err(BrowseError::BadName);
            }
            let base = self.folder_at(existing.to_owned())?;
            let target = rest.iter().rev().fold(base, |path, name| path.join(name));
            if self.guards(&target) {
                return Err(BrowseError::Protected { path });
            }
            std::fs::create_dir_all(&target).map_err(|source| BrowseError::Create {
                path: path.clone(),
                source,
            })?;
        }
        self.folder_at(path)
    }
}

impl Gateway {
    pub(super) fn fence(&self) -> Result<Fence> {
        let root = self.lock()?.root.clone();
        Ok(Fence::new(
            &root,
            std::env::var_os("HOME").map(PathBuf::from),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Layout {
        _directory: tempfile::TempDir,
        home: PathBuf,
        state: PathBuf,
        fence: Fence,
    }

    fn layout() -> Layout {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let home = base.join("home");
        let state = home.join(".agent206-test");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(home.join("code/alpha")).unwrap();
        std::fs::create_dir_all(home.join("Beta")).unwrap();
        std::fs::create_dir_all(home.join(".config")).unwrap();
        std::fs::write(home.join("notes.txt"), "not a folder").unwrap();
        let fence = Fence::new(&state, Some(home.clone()));
        Layout {
            _directory: directory,
            home,
            state,
            fence,
        }
    }

    fn names(listing: &FolderListing) -> Vec<&str> {
        listing.entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn home_is_listed_by_default_without_files_or_state() {
        let layout = layout();
        let listing = layout.fence.list(None).unwrap();
        assert_eq!(listing.path, layout.home.to_string_lossy());
        assert_eq!(names(&listing), [".config", "Beta", "code"]);
        assert!(listing.entries[0].hidden && !listing.entries[1].hidden);
        assert_eq!(
            listing.parent.as_deref(),
            layout.home.parent().map(|p| p.to_str().unwrap())
        );
        assert_eq!(listing.child("code"), format!("{}/code", listing.path));
    }

    #[test]
    fn tilde_paths_and_protected_folders() {
        let layout = layout();
        let listing = layout.fence.list(Some("~/code")).unwrap();
        assert_eq!(names(&listing), ["alpha"]);
        assert!(matches!(
            layout.fence.list(Some(&layout.state.to_string_lossy())),
            Err(BrowseError::Protected { .. })
        ));
        // Only Linux has /proc; elsewhere it is simply missing.
        #[cfg(target_os = "linux")]
        assert!(matches!(
            layout.fence.list(Some("/proc")),
            Err(BrowseError::Protected { .. })
        ));
        assert!(matches!(
            layout.fence.list(Some("code")),
            Err(BrowseError::NotAbsolute { .. })
        ));
        assert!(matches!(
            layout.fence.list(Some("~/notes.txt")),
            Err(BrowseError::NotFolder { .. })
        ));
        assert!(matches!(
            layout.fence.list(Some("~/missing")),
            Err(BrowseError::Unreadable { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_state_is_neither_listed_nor_followed() {
        let layout = layout();
        std::os::unix::fs::symlink(&layout.state, layout.home.join("code/sneaky")).unwrap();
        assert_eq!(
            names(&layout.fence.list(Some("~/code")).unwrap()),
            ["alpha"]
        );
        assert!(matches!(
            layout.fence.list(Some("~/code/sneaky")),
            Err(BrowseError::Protected { .. })
        ));
    }

    #[test]
    fn folders_are_made_once_and_only_with_plain_names() {
        let layout = layout();
        let made = layout.fence.create("~/code", "gamma").unwrap();
        assert_eq!(made.path, layout.home.join("code/gamma").to_string_lossy());
        assert!(made.entries.is_empty());
        assert!(matches!(
            layout.fence.create("~/code", "gamma"),
            Err(BrowseError::Exists { .. })
        ));
        for bad in ["", ".", "..", "a/b", "a\\b"] {
            assert!(matches!(
                layout.fence.create("~/code", bad),
                Err(BrowseError::BadName)
            ));
        }
        assert!(matches!(
            layout.fence.create(&layout.state.to_string_lossy(), "x"),
            Err(BrowseError::Protected { .. })
        ));
    }

    #[test]
    fn workspaces_are_made_only_when_asked_and_never_in_state() {
        let layout = layout();
        assert!(matches!(
            layout.fence.workspace("~/new/project", false),
            Err(BrowseError::Unreadable { .. })
        ));
        let made = layout.fence.workspace("~/new/project", true).unwrap();
        assert_eq!(made, layout.home.join("new/project"));
        assert!(made.is_dir());
        // An existing folder is used as it is.
        assert_eq!(
            layout.fence.workspace("~/code/alpha", true).unwrap(),
            layout.home.join("code/alpha")
        );
        let inside = layout.state.join("projects/x");
        assert!(matches!(
            layout.fence.workspace(&inside.to_string_lossy(), true),
            Err(BrowseError::Protected { .. })
        ));
        assert!(!inside.exists());
        assert!(matches!(
            layout.fence.workspace("~/new/../escape", true),
            Err(BrowseError::BadName)
        ));
        assert!(matches!(
            layout
                .fence
                .workspace(&layout.state.to_string_lossy(), false),
            Err(BrowseError::Protected { .. })
        ));
        // A folder whose name ends in a space is used as named, not trimmed.
        let spaced = layout.home.join("Client ");
        std::fs::create_dir(&spaced).unwrap();
        let text = format!("{} ", layout.home.join("Client").display());
        assert_eq!(layout.fence.workspace(&text, true).unwrap(), spaced);
        assert!(!layout.home.join("Client").exists());
        // Without create, a relative path resolves from the working directory.
        let here = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        assert_eq!(layout.fence.workspace(".", false).unwrap(), here);
        assert!(matches!(
            layout.fence.workspace("relative/new", true),
            Err(BrowseError::NotAbsolute { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn protected_folders_that_do_not_exist_yet_are_never_made() {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let state = base.join("state");
        let real = base.join("real");
        std::fs::create_dir(&state).unwrap();
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, base.join("Library")).unwrap();
        let mut fence = Fence::new(&state, Some(base.clone()));
        // Credential folders not made yet, one under a linked parent.
        fence
            .protected
            .push(resolve(&base.join("Library/Keychains")));
        fence.protected.push(resolve(&base.join(".ssh")));
        assert!(matches!(
            fence.create(&base.to_string_lossy(), ".ssh"),
            Err(BrowseError::Protected { .. })
        ));
        assert!(!base.join(".ssh").exists());
        assert!(matches!(
            fence.workspace(&real.join("Keychains/p").to_string_lossy(), true),
            Err(BrowseError::Protected { .. })
        ));
        assert!(!real.join("Keychains").exists());
    }
}
