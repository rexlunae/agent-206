//! Reads the user's agent profiles (`a206_core::profiles`) from the gateway
//! profile's `agent-profiles` directory.
//!
//! Each `<id>.toml` file is one profile. A file that cannot be used is
//! reported beside the profiles that can, so one mistake does not hide the
//! rest. Only regular files are read, each bounded; the directory is in the
//! gateway's protected state, which agents' tools cannot write.
use a206_core::{
    AgentProfile, AgentProfileDraft, AgentProfiles, Capability, ErrorKind, Mode, ModelKey,
    ProfileProblem, ProviderConfig,
    profiles::{MAX_DESCRIPTION, MAX_FILE, MAX_INSTRUCTIONS, MAX_NAME, MAX_PROFILES, valid_id},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Why profiles, or one profile, could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("could not list the agent profile directory {path}")]
    Directory {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not read the profile file")]
    Read(#[source] std::io::Error),
    #[error("profile files must be regular files")]
    NotRegular,
    #[error("the profile directory must be a regular directory, not a symbolic link")]
    NotDirectory,
    #[error("these files are limited to {limit} bytes")]
    TooLarge { limit: u64 },
    #[error("the profile file is not UTF-8 text")]
    Utf8(#[source] std::string::FromUtf8Error),
    #[error("the profile file is not valid profile TOML")]
    Parse(#[source] toml::de::Error),
    #[error("could not encode the profile TOML")]
    Encode(#[source] toml::ser::Error),
    #[error("could not write the profile file")]
    Write(#[source] std::io::Error),
    #[error("the profile changed after it was loaded; refresh and try again")]
    Conflict,
    #[error("the gateway profile writer is unavailable")]
    WriterPoisoned,
    #[error(
        "profile file names must be 1–64 lowercase letters, digits, `-` or `_`, ending in `.toml`"
    )]
    Id,
    #[error("`name` must be 1–{MAX_NAME} bytes")]
    Name,
    #[error("`description` is limited to {MAX_DESCRIPTION} bytes")]
    Description,
    #[error("`instructions` are limited to {MAX_INSTRUCTIONS} bytes")]
    Instructions,
    #[error("`connection` names which connection lists `model`, so it needs `model`")]
    ConnectionWithoutModel,
    #[error("only the first {limit} files are read")]
    TooMany { limit: usize },
    #[error("no agent profile is named `{0}`")]
    Unknown(String),
    #[error("agent profile `{0}` could not be read")]
    Unusable(String, #[source] Box<ProfileError>),
    #[error("profile `{profile}` uses {expected:?} mode, not {requested:?}")]
    Mode {
        profile: String,
        expected: Mode,
        requested: Mode,
    },
    #[error(
        "profile `{profile}` names model `{model}`, which is not permitted for these subagents"
    )]
    ModelDenied { profile: String, model: String },
    #[error(
        "profile `{profile}` names model `{model}`, which several connections list; add `connection`"
    )]
    AmbiguousModel { profile: String, model: String },
    #[error("profile `{profile}` uses model `{model}`, not the one requested")]
    ModelMismatch { profile: String, model: String },
}
impl crate::error::Classified for ProfileError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Directory { .. } | Self::Read(_) => return None,
            Self::NotRegular
            | Self::NotDirectory
            | Self::TooLarge { .. }
            | Self::Utf8(_)
            | Self::Parse(_)
            | Self::Id
            | Self::Name
            | Self::Description
            | Self::Instructions
            | Self::ConnectionWithoutModel
            | Self::TooMany { .. }
            | Self::Mode { .. }
            | Self::AmbiguousModel { .. }
            | Self::ModelMismatch { .. } => ErrorKind::InvalidRequest,
            Self::Conflict => ErrorKind::Conflict,
            Self::WriterPoisoned => ErrorKind::Internal,
            Self::Unusable(..) => ErrorKind::InvalidRequest,
            Self::Unknown(_) => ErrorKind::NotFound,
            Self::ModelDenied { .. } => ErrorKind::PermissionDenied,
            Self::Encode(_) => ErrorKind::Internal,
            Self::Write(_) => return None,
        })
    }
}

/// A profile file's fields, as the user writes them.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    description: Option<String>,
    mode: Option<Mode>,
    model: Option<String>,
    connection: Option<String>,
    capabilities: Option<BTreeSet<Capability>>,
    #[serde(default)]
    instructions: String,
}

/// Every profile in `dir`, by ID, with the files that could not be used. A
/// missing directory holds no profiles.
pub fn load(dir: &Path) -> Result<AgentProfiles, ProfileError> {
    let (profiles, problems) = load_dir(
        dir,
        MAX_FILE,
        MAX_PROFILES,
        "Additional profile files",
        |s| parse(&s.id, &s.text, s.digest),
    )?;
    Ok(AgentProfiles { profiles, problems })
}

/// The profile named `id` in `dir`.
pub fn find(dir: &Path, id: &str) -> Result<AgentProfile, ProfileError> {
    match source(dir, id, MAX_FILE) {
        Ok(None) => Err(ProfileError::Unknown(id.into())),
        Ok(Some(s)) => parse(&s.id, &s.text, s.digest),
        Err(error) => Err(error),
    }
    .map_err(|error| match error {
        ProfileError::Unknown(_) => error,
        error => ProfileError::Unusable(id.into(), Box::new(error)),
    })
}

/// One `<id>.toml` file's ID, text and SHA-256.
pub(crate) struct Source {
    pub id: String,
    pub text: String,
    pub digest: String,
}

/// Each usable file of a directory of `<id>.toml` files, read with `parse`,
/// in name order, beside a problem for each that is not. At most `limit`
/// are read; `excess` names the rest. A missing directory holds none.
pub(crate) fn load_dir<T, E>(
    dir: &Path,
    max_file: u64,
    limit: usize,
    excess: &str,
    parse: impl Fn(Source) -> Result<T, E>,
) -> Result<(Vec<T>, Vec<ProfileProblem>), ProfileError>
where
    E: std::error::Error + crate::error::Classified + From<ProfileError> + 'static,
{
    let directory = |source| ProfileError::Directory {
        path: dir.to_owned(),
        source,
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Default::default());
        }
        Err(source) => return Err(directory(source)),
    };
    let mut files = BTreeSet::new();
    let mut more = false;
    for entry in entries {
        let path = entry.map_err(directory)?.path();
        if path.extension().is_some_and(|e| e == "toml") {
            files.insert(path);
            if files.len() > limit {
                files.pop_last();
                more = true;
            }
        }
    }
    let (mut found, mut problems) = (vec![], vec![]);
    for path in &files {
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match read(path, max_file).map_err(E::from).and_then(&parse) {
            Ok(item) => found.push(item),
            Err(error) => problems.push(ProfileProblem {
                file,
                error: crate::error::report(&error),
            }),
        }
    }
    if more {
        problems.push(ProfileProblem {
            file: excess.into(),
            error: crate::error::report(&ProfileError::TooMany { limit }),
        });
    }
    Ok((found, problems))
}

/// The file `<id>.toml` in `dir`, or `None` if there is none.
pub(crate) fn source(dir: &Path, id: &str, max_file: u64) -> Result<Option<Source>, ProfileError> {
    if !valid_id(id) {
        return Ok(None);
    }
    let path = dir.join(format!("{id}.toml"));
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => read(&path, max_file).map(Some),
    }
}

fn read(path: &Path, max_file: u64) -> Result<Source, ProfileError> {
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|id| valid_id(id))
        .ok_or(ProfileError::Id)?;
    let metadata = std::fs::symlink_metadata(path).map_err(ProfileError::Read)?;
    if !metadata.is_file() {
        return Err(ProfileError::NotRegular);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(ProfileError::Read)?
        .take(max_file + 1)
        .read_to_end(&mut bytes)
        .map_err(ProfileError::Read)?;
    if bytes.len() as u64 > max_file {
        return Err(ProfileError::TooLarge { limit: max_file });
    }
    let digest = crate::instructions::hex(&Sha256::digest(&bytes));
    let text = String::from_utf8(bytes).map_err(ProfileError::Utf8)?;
    Ok(Source {
        id: id.into(),
        text,
        digest,
    })
}

/// `text` trimmed, or `None` when blank; refused when over `limit` bytes.
pub(crate) fn optional(
    text: Option<String>,
    limit: usize,
    error: ProfileError,
) -> Result<Option<String>, ProfileError> {
    let text = text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    match text {
        Some(t) if t.len() > limit => Err(error),
        text => Ok(text),
    }
}

/// A profile from its file's text.
pub fn parse(id: &str, text: &str, digest: String) -> Result<AgentProfile, ProfileError> {
    if !valid_id(id) {
        return Err(ProfileError::Id);
    }
    let file: File = toml::from_str(text).map_err(ProfileError::Parse)?;
    let name = file.name.trim();
    if name.is_empty() || name.len() > MAX_NAME {
        return Err(ProfileError::Name);
    }
    let description = optional(file.description, MAX_DESCRIPTION, ProfileError::Description)?;
    if file.instructions.len() > MAX_INSTRUCTIONS {
        return Err(ProfileError::Instructions);
    }
    let model = file
        .model
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty());
    let connection = file
        .connection
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty());
    if connection.is_some() && model.is_none() {
        return Err(ProfileError::ConnectionWithoutModel);
    }
    Ok(AgentProfile {
        id: id.into(),
        name: name.into(),
        description,
        mode: file.mode,
        model,
        connection,
        capabilities: file.capabilities,
        instructions: file.instructions.trim().to_owned(),
        digest,
    })
}

/// Validate and atomically create or update one profile. An update must name
/// the digest that was reviewed; a create refuses to replace an existing file.
pub fn save(
    dir: &Path,
    draft: AgentProfileDraft,
    expected_digest: Option<&str>,
) -> Result<AgentProfile, ProfileError> {
    let file = File {
        name: draft.name,
        description: draft.description,
        mode: draft.mode,
        model: draft.model,
        connection: draft.connection,
        capabilities: draft.capabilities,
        instructions: draft.instructions,
    };
    let text = toml::to_string(&file).map_err(ProfileError::Encode)?;
    let digest = crate::instructions::hex(&Sha256::digest(text.as_bytes()));
    let profile = parse(&draft.id, &text, digest)?;
    write_file(
        dir,
        &draft.id,
        text.as_bytes(),
        expected_digest,
        MAX_FILE,
        MAX_PROFILES,
    )?;
    Ok(profile)
}

/// Atomically write a bounded TOML file under a protected gateway directory.
/// `None` creates only; `Some` updates only the exact file the user reviewed.
pub(crate) fn write_file(
    dir: &Path,
    id: &str,
    contents: &[u8],
    expected_digest: Option<&str>,
    max_file: u64,
    limit: usize,
) -> Result<(), ProfileError> {
    let _writer = WRITE_LOCK
        .lock()
        .map_err(|_| ProfileError::WriterPoisoned)?;
    if !valid_id(id) {
        return Err(ProfileError::Id);
    }
    if contents.len() as u64 > max_file {
        return Err(ProfileError::TooLarge { limit: max_file });
    }
    let directory = open_write_dir(dir)?;
    let name = format!("{id}.toml");
    let current = read_current(&directory, &name, max_file)?;
    match (expected_digest, current.as_deref()) {
        (Some(expected), Some(bytes)) if file_digest(bytes) == expected => {}
        (Some(_), _) | (None, Some(_)) => return Err(ProfileError::Conflict),
        (None, None) => {
            let entries = directory
                .read_dir(".")
                .map_err(|source| ProfileError::Directory {
                    path: dir.to_owned(),
                    source,
                })?;
            let mut count = 0;
            for entry in entries {
                let entry = entry.map_err(|source| ProfileError::Directory {
                    path: dir.to_owned(),
                    source,
                })?;
                if Path::new(&entry.file_name())
                    .extension()
                    .is_some_and(|extension| extension == "toml")
                {
                    count += 1;
                }
            }
            if count >= limit {
                return Err(ProfileError::TooMany { limit });
            }
        }
    }

    let temporary = format!(".agent206-{}.tmp", uuid::Uuid::new_v4().simple());
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = directory
        .open_with(&temporary, &options)
        .map_err(ProfileError::Write)?;
    let staged = StagedFile {
        directory: &directory,
        name: temporary,
        removed: false,
    };
    file.write_all(contents).map_err(ProfileError::Write)?;
    file.sync_all().map_err(ProfileError::Write)?;
    drop(file);

    let published = match expected_digest {
        Some(expected_digest) => {
            let latest = read_current(&directory, &name, max_file)?;
            if latest
                .as_deref()
                .is_none_or(|bytes| file_digest(bytes) != expected_digest)
            {
                Err(ProfileError::Conflict)
            } else {
                directory
                    .rename(&staged.name, &directory, &name)
                    .map_err(ProfileError::Write)
            }
        }
        None => directory
            .hard_link(&staged.name, &directory, &name)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    ProfileError::Conflict
                } else {
                    ProfileError::Write(error)
                }
            }),
    };
    published?;
    staged.remove()?;
    sync_directory(&directory)?;
    Ok(())
}

/// Remove the file `<id>.toml` from a protected gateway directory, only when
/// it is still the exact file the user reviewed (`expected_digest`).
pub(crate) fn remove_file(
    dir: &Path,
    id: &str,
    expected_digest: &str,
    max_file: u64,
) -> Result<(), ProfileError> {
    let _writer = WRITE_LOCK
        .lock()
        .map_err(|_| ProfileError::WriterPoisoned)?;
    if !valid_id(id) {
        return Err(ProfileError::Id);
    }
    let directory = open_write_dir(dir)?;
    let name = format!("{id}.toml");
    match read_current(&directory, &name, max_file)? {
        Some(bytes) if file_digest(&bytes) == expected_digest => {}
        _ => return Err(ProfileError::Conflict),
    }
    directory.remove_file(&name).map_err(ProfileError::Write)?;
    sync_directory(&directory)
}

/// The token in the marker file `<id>.<suffix>` of a protected gateway
/// directory, or `None` when there is no marker.
pub(crate) fn mark(dir: &Path, id: &str, suffix: &str) -> Result<Option<String>, ProfileError> {
    if !valid_id(id) {
        return Err(ProfileError::Id);
    }
    match std::fs::read_to_string(dir.join(format!("{id}.{suffix}"))) {
        Ok(token) => Ok(Some(token)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ProfileError::Directory {
            path: dir.to_owned(),
            source,
        }),
    }
}

/// Durably replace the marker file `<id>.<suffix>` with one holding `token`,
/// or remove it (`None`).
pub(crate) fn set_mark(
    dir: &Path,
    id: &str,
    suffix: &str,
    token: Option<&str>,
) -> Result<(), ProfileError> {
    let _writer = WRITE_LOCK
        .lock()
        .map_err(|_| ProfileError::WriterPoisoned)?;
    if !valid_id(id) {
        return Err(ProfileError::Id);
    }
    let directory = open_write_dir(dir)?;
    let name = format!("{id}.{suffix}");
    match token {
        Some(token) => {
            let temporary = format!(".agent206-{}.tmp", uuid::Uuid::new_v4().simple());
            let mut options = cap_std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            let mut file = directory
                .open_with(&temporary, &options)
                .map_err(ProfileError::Write)?;
            let staged = StagedFile {
                directory: &directory,
                name: temporary,
                removed: false,
            };
            file.write_all(token.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(ProfileError::Write)?;
            drop(file);
            directory
                .rename(&staged.name, &directory, &name)
                .map_err(ProfileError::Write)?;
            staged.remove()?;
        }
        None => match directory.remove_file(&name) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(ProfileError::Write(error)),
        },
    }
    sync_directory(&directory)
}

struct StagedFile<'a> {
    directory: &'a cap_std::fs::Dir,
    name: String,
    removed: bool,
}
impl StagedFile<'_> {
    fn remove(mut self) -> Result<(), ProfileError> {
        match self.directory.remove_file(&self.name) {
            Ok(()) => self.removed = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.removed = true,
            Err(error) => return Err(ProfileError::Write(error)),
        }
        Ok(())
    }
}
impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        if let Err(error) = self.directory.remove_file(&self.name)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not remove a profile staging file"
            );
        }
    }
}

fn open_write_dir(dir: &Path) -> Result<cap_std::fs::Dir, ProfileError> {
    let parent_path = dir.parent().ok_or(ProfileError::Id)?;
    let name = dir
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or(ProfileError::Id)?;
    let parent = cap_std::fs::Dir::open_ambient_dir(parent_path, cap_std::ambient_authority())
        .map_err(|source| ProfileError::Directory {
            path: parent_path.to_owned(),
            source,
        })?;
    let created = match parent.symlink_metadata(name) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => false,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            parent.create_dir(name).map_err(ProfileError::Write)?;
            true
        }
        Ok(_) => return Err(ProfileError::NotDirectory),
        Err(source) => {
            return Err(ProfileError::Directory {
                path: dir.to_owned(),
                source,
            });
        }
    };
    if created {
        sync_directory(&parent)?;
    }
    parent
        .open_dir(name)
        .map_err(|source| ProfileError::Directory {
            path: dir.to_owned(),
            source,
        })
}

fn sync_directory(directory: &cap_std::fs::Dir) -> Result<(), ProfileError> {
    #[cfg(unix)]
    directory
        .open(".")
        .map_err(ProfileError::Write)?
        .sync_all()
        .map_err(ProfileError::Write)?;
    Ok(())
}

fn read_current(
    directory: &cap_std::fs::Dir,
    name: &str,
    max_file: u64,
) -> Result<Option<Vec<u8>>, ProfileError> {
    match directory.symlink_metadata(name) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(ProfileError::NotRegular),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(ProfileError::Read(source)),
    }
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits());
    }
    let file = directory
        .open_with(name, &options)
        .map_err(ProfileError::Read)?;
    if !file.metadata().map_err(ProfileError::Read)?.is_file() {
        return Err(ProfileError::NotRegular);
    }
    let mut bytes = Vec::new();
    file.take(max_file + 1)
        .read_to_end(&mut bytes)
        .map_err(ProfileError::Read)?;
    if bytes.len() as u64 > max_file {
        return Err(ProfileError::TooLarge { limit: max_file });
    }
    Ok(Some(bytes))
}

fn file_digest(bytes: &[u8]) -> String {
    crate::instructions::hex(&Sha256::digest(bytes))
}

/// The one permitted model `profile` names, if it names one.
pub fn model(
    profile: &AgentProfile,
    permitted: &BTreeSet<ModelKey>,
    providers: &[ProviderConfig],
) -> Result<Option<ModelKey>, ProfileError> {
    let Some(name) = &profile.model else {
        return Ok(None);
    };
    let mut matching = permitted.iter().filter(|key| profile.names(key, providers));
    match (matching.next(), matching.next()) {
        (Some(key), None) => Ok(Some(key.clone())),
        (Some(_), Some(_)) => Err(ProfileError::AmbiguousModel {
            profile: profile.id.clone(),
            model: name.clone(),
        }),
        (None, _) => Err(ProfileError::ModelDenied {
            profile: profile.id.clone(),
            model: name.clone(),
        }),
    }
}

/// Check a subagent request against `profile`: its mode and model must be
/// the profile's, where it names them. Returns the capabilities left of
/// `requested` once the profile narrows them.
pub fn admit(
    profile: &AgentProfile,
    mode: Mode,
    key: &ModelKey,
    permitted: &BTreeSet<ModelKey>,
    providers: &[ProviderConfig],
    requested: BTreeSet<Capability>,
) -> Result<BTreeSet<Capability>, ProfileError> {
    if let Some(expected) = profile.mode.filter(|m| *m != mode) {
        return Err(ProfileError::Mode {
            profile: profile.id.clone(),
            expected,
            requested: mode,
        });
    }
    if let Some(expected) = model(profile, permitted, providers)?
        && &expected != key
    {
        return Err(ProfileError::ModelMismatch {
            profile: profile.id.clone(),
            model: expected.model,
        });
    }
    Ok(match &profile.capabilities {
        Some(most) => requested.intersection(most).copied().collect(),
        None => requested,
    })
}

#[cfg(test)]
mod tests;
