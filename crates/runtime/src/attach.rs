//! Files and folders on the gateway's host that the user attaches to a
//! message (`Command::AttachPaths`). A file becomes a text document or an
//! image; a folder becomes its listing and the text of its files, leaving
//! out `.git` and what git ignores, within the message's budget.
//!
//! A relative path is in the conversation's project. Any other path the user
//! names is read when it is not protected: the gateway's own state, the
//! credential paths sandboxes hide, `/proc`, and, for a folder, one that
//! holds the home directory or the state directory.
use crate::error::Classified;
use crate::extension_host::{entries, read_entry, read_limited, walk_attached};
use a206_core::{
    AttachedPath, ErrorKind, ImageType, MAX_IMAGE_BYTES, PathKind, PathSuggestion, TextAttachment,
};
use a206_extensions::abi::{EntryKind, HostErrorCode, HostFailure};
use std::{
    ops::ControlFlow,
    path::{Path, PathBuf},
};

/// The most paths one request attaches.
pub const MAX_PATHS: usize = 8;
/// The most a message's text documents hold, with its text.
pub const MAX_ROOM: usize = 128 * 1024;
/// The most directory entries one folder's walk reads.
pub const MAX_WALKED: usize = 20_000;
/// The most entries one folder's listing names.
pub const MAX_LISTED: usize = 2_000;
/// The most completions one request returns.
pub const MAX_SUGGESTIONS: usize = 50;
/// The longest path accepted.
pub const MAX_PATH: usize = 4096;

/// What a stored text attachment takes beyond its text: its name and, for
/// one read from a path, the path and what was removed from it. Admission
/// counts it, so a long path cannot eat the room kept for the reply.
pub fn metadata_size(attachment: &TextAttachment) -> usize {
    const FIELDS: usize = 64;
    attachment.name.len()
        + attachment
            .redacted
            .iter()
            .map(|kind| kind.len() + 8)
            .sum::<usize>()
        + attachment
            .path
            .as_ref()
            .map_or(0, |path| FIELDS + path.path.len())
}

/// Why a path could not be attached.
#[derive(Debug, thiserror::Error)]
pub enum AttachError {
    #[error("attach at most {MAX_PATHS} paths at once")]
    TooMany,
    #[error("the path is empty, too long or has control characters")]
    Invalid,
    #[error("{path} is relative, and this conversation has no project")]
    NoProject { path: String },
    #[error("{path} does not exist or cannot be read")]
    Missing {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is protected: Agent 206's own state, credentials and /proc cannot be attached")]
    Protected { path: String },
    #[error("{path} holds the home directory or Agent 206's state; attach a folder inside it")]
    TooBroad { path: String },
    #[error("{path} is neither a regular file nor a folder")]
    NotFile { path: String },
    #[error("{path} is not UTF-8 text or a PNG, JPEG, GIF or WebP image")]
    Binary { path: String },
    #[error("{path} does not fit in what is left of the message's {MAX_ROOM} bytes")]
    TooLarge { path: String },
    #[error("{path} is no longer the folder that was attached; attach it again")]
    Moved { path: String },
    #[error("an image must be at most {MAX_IMAGE_BYTES} bytes")]
    ImageTooLarge { path: String },
    #[error("{path} could not be read")]
    Read {
        path: String,
        #[source]
        source: HostFailure,
    },
}
impl Classified for AttachError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Missing { .. } => ErrorKind::NotFound,
            Self::Protected { .. } | Self::TooBroad { .. } => ErrorKind::PermissionDenied,
            Self::Read { source, .. } if source.code == HostErrorCode::NotFound => {
                ErrorKind::NotFound
            }
            Self::Read { .. } => ErrorKind::Storage,
            Self::Moved { .. } => ErrorKind::Conflict,
            _ => ErrorKind::InvalidRequest,
        })
    }
}
type Result<T, E = AttachError> = std::result::Result<T, E>;

/// Where paths resolve and what may not be attached.
#[derive(Debug, Clone)]
pub struct Rules {
    /// The conversation's project root.
    pub project: Option<PathBuf>,
    pub home: Option<PathBuf>,
    /// The gateway's state directory.
    pub state_root: PathBuf,
    /// Credential paths sandboxes hide.
    pub hidden: Vec<PathBuf>,
}

/// Attachment rules for files selected on this computer (for example, from
/// a desktop file picker while connected to a remote SSH gateway). Protects
/// Agent 206's local state directory, sandbox-hidden credential paths, and
/// `/proc`.
pub fn local_rules(state_root: Option<PathBuf>) -> Rules {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let state_root = state_root
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| home.as_ref().map(|h| h.join(".local/share/agent206")))
        .unwrap_or_else(|| PathBuf::from("/proc"));
    let mut hidden = a206_sandbox::hidden_home_paths();
    hidden.push(state_root.clone());
    Rules {
        project: None,
        home,
        state_root,
        hidden,
    }
}

/// One attached path as read.
#[derive(Debug)]
pub enum Attached {
    Text(TextAttachment),
    /// An image file, to stage with the image store.
    Image {
        name: String,
        data: Vec<u8>,
    },
}

/// A path checked against the rules: where to read it from.
struct Resolved {
    /// The canonical path.
    canonical: PathBuf,
    /// The directory reads are confined to, and the path below it.
    root: PathBuf,
    below: String,
    kind: PathKind,
}

fn valid(path: &str) -> bool {
    !path.trim().is_empty() && path.len() <= MAX_PATH && !path.chars().any(char::is_control)
}

impl Rules {
    /// `path` as typed, made absolute: `~` is the home directory and a
    /// relative path is in the project.
    fn absolute(&self, path: &str) -> Result<PathBuf> {
        if let Some(rest) = path.strip_prefix('~')
            && (rest.is_empty() || rest.starts_with('/'))
            && let Some(home) = &self.home
        {
            return Ok(home.join(rest.trim_start_matches('/')));
        }
        let path = Path::new(path);
        if path.is_absolute() {
            return Ok(path.to_owned());
        }
        let project = self
            .project
            .as_ref()
            .ok_or_else(|| AttachError::NoProject {
                path: path.display().to_string(),
            })?;
        Ok(project.join(path))
    }
    fn canonical(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
    }
    /// Refuse `canonical` when it is protected, or, for a folder, when it
    /// holds something protected or the home directory.
    fn check(&self, canonical: &Path, folder: bool, typed: &str) -> Result<()> {
        let protected: Vec<PathBuf> = [PathBuf::from("/proc"), Self::canonical(&self.state_root)]
            .into_iter()
            .chain(self.hidden.iter().map(|hidden| Self::canonical(hidden)))
            .collect();
        if protected.iter().any(|inner| canonical.starts_with(inner)) {
            return Err(AttachError::Protected {
                path: typed.to_owned(),
            });
        }
        let home = self.home.as_deref().map(Self::canonical);
        if folder
            && protected
                .iter()
                .chain(home.as_ref())
                .any(|inner| inner.starts_with(canonical))
        {
            return Err(AttachError::TooBroad {
                path: typed.to_owned(),
            });
        }
        Ok(())
    }
    /// Resolve and check `typed`.
    fn resolve(&self, typed: &str) -> Result<Resolved> {
        if !valid(typed) {
            return Err(AttachError::Invalid);
        }
        let absolute = self.absolute(typed.trim())?;
        let canonical =
            std::fs::canonicalize(&absolute).map_err(|source| AttachError::Missing {
                path: typed.to_owned(),
                source,
            })?;
        let metadata = std::fs::metadata(&canonical).map_err(|source| AttachError::Missing {
            path: typed.to_owned(),
            source,
        })?;
        let kind = if metadata.is_dir() {
            PathKind::Directory
        } else if metadata.is_file() {
            PathKind::File
        } else {
            return Err(AttachError::NotFile {
                path: typed.to_owned(),
            });
        };
        self.check(&canonical, kind == PathKind::Directory, typed)?;
        let (root, below) = self.confine(&canonical, kind);
        Ok(Resolved {
            canonical,
            root,
            below,
            kind,
        })
    }
    /// The directory reads of `canonical` are confined to: the git work tree
    /// holding it below the home directory, so all of its ignore rules apply
    /// even to a project rooted inside it, otherwise the project when it is
    /// inside it, otherwise the folder itself or the file's parent. Reads
    /// stay below `canonical` whichever root is chosen.
    fn confine(&self, canonical: &Path, kind: PathKind) -> (PathBuf, String) {
        let below = |root: &Path| {
            canonical
                .strip_prefix(root)
                .ok()
                .map(|below| below.to_string_lossy().into_owned())
        };
        let start = match kind {
            PathKind::Directory => canonical,
            PathKind::File => canonical.parent().unwrap_or(canonical),
        };
        let home = self.home.as_deref().map(Self::canonical);
        for ancestor in start.ancestors() {
            // A home directory kept in git would read the user's whole
            // home's ignore rules; never look above it.
            if home.as_deref() == Some(ancestor) {
                break;
            }
            if ancestor.join(".git").exists()
                && let Some(rest) = below(ancestor)
            {
                return (ancestor.to_owned(), rest);
            }
        }
        // Outside git, a project path is read as the project's.
        if let Some(project) = self.project.as_deref().map(Self::canonical)
            && let Some(rest) = below(&project)
        {
            return (project, rest);
        }
        (start.to_owned(), below(start).unwrap_or_default())
    }
}

/// Read `typed` for a message with `room` bytes left for text.
pub fn read(rules: &Rules, typed: &str, room: usize) -> Result<Attached> {
    let resolved = rules.resolve(typed)?;
    let shown = resolved.canonical.display().to_string();
    let name = resolved
        .canonical
        .file_name()
        .map_or_else(|| shown.clone(), |name| name.to_string_lossy().into_owned());
    let failed = |source: HostFailure| AttachError::Read {
        path: typed.to_owned(),
        source,
    };
    match resolved.kind {
        PathKind::File => {
            let limit = room.max(MAX_IMAGE_BYTES) as u64;
            let bytes = read_limited(resolved.root.clone(), &resolved.below, limit)
                .map_err(failed)?
                .ok_or_else(|| AttachError::TooLarge {
                    path: typed.to_owned(),
                })?;
            if ImageType::sniff(&bytes).is_some() {
                if bytes.len() > MAX_IMAGE_BYTES {
                    return Err(AttachError::ImageTooLarge {
                        path: typed.to_owned(),
                    });
                }
                return Ok(Attached::Image { name, data: bytes });
            }
            if bytes.len() > room {
                return Err(AttachError::TooLarge {
                    path: typed.to_owned(),
                });
            }
            let text = text(bytes).ok_or_else(|| AttachError::Binary {
                path: typed.to_owned(),
            })?;
            let mut redacted = Vec::new();
            let text = redact(text, &mut redacted);
            // A marker can be longer than what it replaced.
            if text.len() > room {
                return Err(AttachError::TooLarge {
                    path: typed.to_owned(),
                });
            }
            Ok(Attached::Text(TextAttachment {
                name,
                text,
                redacted,
                path: Some(AttachedPath {
                    path: shown,
                    kind: PathKind::File,
                    included: 1,
                    omitted: 0,
                    truncated: false,
                }),
            }))
        }
        PathKind::Directory => {
            let folder = folder(&resolved, &shown, room)
                .map_err(failed)?
                .ok_or_else(|| AttachError::TooLarge {
                    path: typed.to_owned(),
                })?;
            Ok(Attached::Text(TextAttachment {
                name: format!("{name}/"),
                text: folder.text,
                path: Some(AttachedPath {
                    path: shown,
                    kind: PathKind::Directory,
                    included: folder.included,
                    omitted: folder.omitted,
                    truncated: folder.truncated,
                }),
                redacted: folder.redacted,
            }))
        }
    }
}

/// `text` without credential-shaped values (API keys, tokens, private
/// keys), adding the kinds removed to `kinds` once each: a folder the user
/// attaches can hold a tool's sign-in file.
pub fn redact(text: String, kinds: &mut Vec<String>) -> String {
    match a206_leak_scan::redact(&text) {
        None => text,
        Some(redacted) => {
            for found in redacted.found {
                if !kinds.iter().any(|kind| kind == found.kind) {
                    kinds.push(found.kind.to_owned());
                }
            }
            kinds.sort();
            redacted.text
        }
    }
}

/// Text when `bytes` are UTF-8 without NUL.
fn text(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
}

/// One entry of a folder's listing.
struct Listed {
    path: String,
    directory: bool,
    /// Why its contents are not included, for a file.
    left_out: Option<&'static str>,
}
struct Folder {
    text: String,
    included: u32,
    omitted: u32,
    truncated: bool,
    redacted: Vec<String>,
}
/// What ends a listing cut to fit the message.
const CUT: &str = "The listing stops here: the rest did not fit the message.\n";

/// A folder's listing and the text of as many of its files, in path order,
/// as fit in `room` bytes with the listing; `None` when not even the
/// listing's heading fits.
fn folder(resolved: &Resolved, shown: &str, room: usize) -> Result<Option<Folder>, HostFailure> {
    let mut redacted = Vec::new();
    let mut listed: Vec<Listed> = Vec::new();
    let mut contents: Vec<(usize, String)> = Vec::new();
    let mut used = 0_usize;
    let truncated = walk_attached(
        resolved.root.clone(),
        &resolved.below,
        MAX_WALKED,
        &mut |directory, name, below, kind| {
            if listed.len() == MAX_LISTED {
                return ControlFlow::Break(());
            }
            let directory_entry = kind == EntryKind::Directory;
            let mut entry = Listed {
                path: below.to_owned(),
                directory: directory_entry,
                left_out: None,
            };
            if kind == EntryKind::File {
                let left = room.saturating_sub(used);
                entry.left_out = match read_entry(directory, name, left as u64) {
                    Ok(Some(bytes)) if ImageType::sniff(&bytes).is_some() => Some("image"),
                    Ok(Some(bytes)) => match text(bytes) {
                        Some(text) => {
                            let text = redact(text, &mut redacted);
                            used += text.len();
                            contents.push((listed.len(), text));
                            None
                        }
                        None => Some("binary"),
                    },
                    Ok(None) => Some("too large"),
                    Err(_) => Some("unreadable"),
                };
            } else if !directory_entry {
                entry.left_out = Some("not a regular file");
            }
            listed.push(entry);
            ControlFlow::Continue(())
        },
    )?;
    // The listing comes first; contents that no longer fit with it are
    // left out from the end.
    let listing = |listed: &[Listed]| {
        let mut text = String::new();
        for entry in listed {
            text.push_str(&match (entry.directory, entry.left_out) {
                (true, _) => format!("{}/\n", entry.path),
                (false, None) => format!("{}\n", entry.path),
                (false, Some(why)) => format!("{} ({why}, not included)\n", entry.path),
            });
        }
        text
    };
    let header = |truncated: bool| {
        let mut header =
            format!("Folder {shown}, listed in path order without .git and what git ignores.\n");
        if truncated {
            header.push_str("The listing stops before the end of the folder.\n");
        }
        header
    };
    let mut text;
    loop {
        text = header(truncated);
        text.push_str(&listing(&listed));
        let body: usize = contents
            .iter()
            .map(|(index, content)| listed[*index].path.len() + content.len() + 16)
            .sum();
        if text.len() + body <= room || contents.is_empty() {
            break;
        }
        if let Some((index, _)) = contents.pop() {
            listed[index].left_out = Some("over the budget");
        }
    }
    for (index, content) in &contents {
        text.push_str(&format!("\n==> {} <==\n{content}", listed[*index].path));
        if !content.ends_with('\n') {
            text.push('\n');
        }
    }
    // A listing too long for the room is cut at a line and says so.
    let mut cut = false;
    if text.len() > room {
        let heading = header(truncated).len();
        if heading + CUT.len() > room {
            return Ok(None);
        }
        let mut end = room - CUT.len();
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let line = text[..end].rfind('\n').map_or(0, |line| line + 1);
        text.truncate(line.max(heading));
        text.push_str(CUT);
        cut = true;
    }
    let files = listed.iter().filter(|entry| !entry.directory).count();
    Ok(Some(Folder {
        text,
        included: contents.len() as u32,
        omitted: (files - contents.len()) as u32,
        truncated: truncated || cut || listed.len() == MAX_LISTED,
        redacted,
    }))
}

/// Completions of `partial`: entries of the folder it names whose names
/// start with its last part. Hidden entries appear only when that part
/// starts with a dot; `.git` and protected paths never do.
pub fn suggest(rules: &Rules, partial: &str) -> Result<Vec<PathSuggestion>> {
    if partial.len() > MAX_PATH || partial.chars().any(char::is_control) {
        return Err(AttachError::Invalid);
    }
    let (folder, prefix) = match partial.rfind('/') {
        Some(slash) => (&partial[..=slash], &partial[slash + 1..]),
        None if partial == "~" => return Ok(vec![]),
        None => ("", partial),
    };
    let absolute = if folder.is_empty() {
        match &rules.project {
            Some(project) => project.clone(),
            None => return Ok(vec![]),
        }
    } else {
        rules.absolute(folder)?
    };
    let Ok(canonical) = std::fs::canonicalize(&absolute) else {
        return Ok(vec![]);
    };
    // A folder may be listed for completion even when it holds the home
    // directory; what is below it is checked entry by entry.
    if rules.check(&canonical, false, folder).is_err() {
        return Ok(vec![]);
    }
    let Ok(listed) = entries(canonical.clone(), "") else {
        return Ok(vec![]);
    };
    let mut found: Vec<PathSuggestion> = listed
        .into_iter()
        .filter(|entry| entry.name.starts_with(prefix))
        .filter(|entry| prefix.starts_with('.') || !entry.name.starts_with('.'))
        .filter(|entry| !entry.name.eq_ignore_ascii_case(".git"))
        .filter_map(|entry| {
            let directory = match entry.kind {
                EntryKind::Directory => true,
                EntryKind::File => false,
                // A symlink completes when it leads somewhere attachable.
                EntryKind::Symlink => std::fs::metadata(canonical.join(&entry.name))
                    .ok()
                    .filter(|metadata| metadata.is_dir() || metadata.is_file())?
                    .is_dir(),
                EntryKind::Other => return None,
            };
            let target = Rules::canonical(&canonical.join(&entry.name));
            rules.check(&target, false, &entry.name).ok()?;
            Some(PathSuggestion {
                path: if directory {
                    format!("{folder}{}/", entry.name)
                } else {
                    format!("{folder}{}", entry.name)
                },
                kind: if directory {
                    PathKind::Directory
                } else {
                    PathKind::File
                },
            })
        })
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found.truncate(MAX_SUGGESTIONS);
    Ok(found)
}

#[cfg(test)]
mod tests;
