//! First-time gateway setup: which gateway a client uses, and the SSH host keys
//! the user confirmed for it. Clients never connect, or launch a local gateway,
//! before a target is saved here or named explicitly with `--remote`.
//!
//! Failures are typed [`ConnectionError`]s, recorded with `tracing` where they
//! occur, so clients can both branch on them (an untrusted host key opens the
//! fingerprint review) and display them without parsing strings.
use a206_core::{GatewayConnection, GatewayProbe, GatewayTarget, HostKey, valid_gateway_name};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

const FILE: &str = "connection.toml";
/// Held while the profile is read, changed and written back.
const LOCK: &str = "connection.lock";
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error(
        "no gateway is configured; run `agent206 gateway setup --local` or \
         `agent206 gateway setup --ssh ssh://user@host`, or choose one in the app"
    )]
    NotConfigured,
    #[error("invalid gateway endpoint {endpoint:?}")]
    InvalidEndpoint {
        endpoint: String,
        #[source]
        source: crate::transport::SshEndpointError,
    },
    #[error("invalid gateway setup in {}", path.display())]
    InvalidSetup {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("could not encode gateway setup for {}", path.display())]
    EncodeSetup {
        path: PathBuf,
        #[source]
        source: toml::ser::Error,
    },
    #[error("could not access {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not run {program}; install OpenSSH")]
    MissingTool {
        program: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{operation} for {host} timed out")]
    TimedOut {
        operation: &'static str,
        host: String,
    },
    #[error("the SSH host key for {host} is not trusted yet; review its fingerprint")]
    UnknownHost { host: String },
    #[error(
        "the SSH host key for {host} changed; confirm the new key with the server's \
         administrator before trusting it"
    )]
    HostKeyChanged { host: String },
    #[error("SSH to {host} works, but `agent206` is not installed on its PATH")]
    NotInstalled { host: String },
    #[error("SSH to {host} failed: {detail}")]
    Ssh {
        host: String,
        exit_code: Option<i32>,
        detail: String,
    },
    #[error("{host} offered no SSH host keys")]
    NoHostKeys { host: String },
    #[error(
        "{host} is reached through a proxy, so its host key cannot be scanned here; \
         connect once with `ssh {host}` to verify and record it, then retry"
    )]
    ProxiedHost { host: String },
    #[error("the host key entry does not match its fingerprint")]
    HostKeyMismatch,
    #[error("{host} no longer offers the key you verified; check its fingerprints again")]
    FingerprintNotOffered { host: String },
    #[error("no gateway is named {name:?}; this profile has {}", known.join(", "))]
    UnknownGateway { name: String, known: Vec<String> },
    #[error("{name:?} cannot name a gateway: use 1–64 lower-case letters, digits, `-` or `_`")]
    InvalidGatewayName { name: String },
    #[error(
        "this profile already has a local gateway, {existing}; a profile runs one local gateway"
    )]
    SecondLocalGateway { existing: String },
    #[error("a gateway is named {name} already")]
    NameTaken { name: String },
    #[error("{name} is the default gateway; make another the default before removing it")]
    RemovingDefault { name: String },
    #[error("two gateways are named {name:?} in {}", path.display())]
    DuplicateGateway { path: PathBuf, name: String },
    /// A client could not run setup work off its UI thread.
    #[error("gateway setup work stopped before finishing")]
    SetupWorker {
        #[source]
        source: Option<std::io::Error>,
    },
}
impl crate::error::Classified for ConnectionError {
    fn kind(&self) -> Option<a206_core::ErrorKind> {
        use a206_core::ErrorKind as K;
        Some(match self {
            Self::NotConfigured | Self::NotInstalled { .. } => K::Unavailable,
            Self::UnknownGateway { .. } => K::NotFound,
            Self::InvalidGatewayName { .. } | Self::DuplicateGateway { .. } => K::InvalidRequest,
            Self::SecondLocalGateway { .. }
            | Self::NameTaken { .. }
            | Self::RemovingDefault { .. } => K::Conflict,
            Self::InvalidEndpoint { .. } | Self::InvalidSetup { .. } => K::InvalidRequest,
            Self::UnknownHost { .. }
            | Self::HostKeyChanged { .. }
            | Self::ProxiedHost { .. }
            | Self::HostKeyMismatch
            | Self::FingerprintNotOffered { .. } => K::PermissionDenied,
            Self::TimedOut { .. } => K::Timeout,
            Self::Ssh { .. } | Self::NoHostKeys { .. } => K::Unavailable,
            Self::EncodeSetup { .. } => K::Internal,
            Self::Io { .. } | Self::MissingTool { .. } | Self::SetupWorker { .. } => return None,
        })
    }
}
type Result<T, E = ConnectionError> = std::result::Result<T, E>;

/// Record a failure where it happens, keeping the structured error for the caller.
fn traced(error: ConnectionError) -> ConnectionError {
    match &error {
        ConnectionError::NotConfigured | ConnectionError::UnknownHost { .. } => {
            tracing::info!(
                error = &error as &dyn std::error::Error,
                "gateway setup needed"
            );
        }
        _ => tracing::warn!(
            error = &error as &dyn std::error::Error,
            "gateway connection failed"
        ),
    }
    error
}
fn io(path: &Path) -> impl FnOnce(std::io::Error) -> ConnectionError + '_ {
    move |source| {
        traced(ConnectionError::Io {
            path: path.to_owned(),
            source,
        })
    }
}

/// The profile holds the gateway target and trusted host keys: owner-only, like
/// the gateway's own state.
fn private_root(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root).map_err(io(root))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).map_err(io(root))?;
    }
    Ok(())
}
/// Keep other clients from changing the profile until the file returned is
/// closed, so that no change is made to what was read before another.
fn held(root: &Path) -> Result<std::fs::File> {
    private_root(root)?;
    let path = root.join(LOCK);
    let mut options = std::fs::OpenOptions::new();
    let file = options.create(true).truncate(false).write(true);
    let file = file.open(&path).map_err(io(&path))?;
    fs2::FileExt::lock_exclusive(&file).map_err(io(&path))?;
    Ok(file)
}
pub fn known_hosts(root: &Path) -> PathBuf {
    root.join("known_hosts")
}
pub fn load(root: &Path) -> Result<Option<GatewayConnection>> {
    let path = root.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(&path)(error)),
    };
    let connection: GatewayConnection = toml::from_str(&text).map_err(|source| {
        traced(ConnectionError::InvalidSetup {
            path: path.clone(),
            source,
        })
    })?;
    checked(&connection, &path)?;
    Ok(Some(connection))
}
/// Every gateway of a profile valid, each name once, at most one local.
fn checked(connection: &GatewayConnection, path: &Path) -> Result<()> {
    let mut local: Option<&str> = None;
    for (name, target) in connection.all() {
        if !valid_gateway_name(name) {
            return Err(traced(ConnectionError::InvalidGatewayName {
                name: name.to_owned(),
            }));
        }
        validate(target)?;
        if *target == GatewayTarget::Local {
            if let Some(existing) = local {
                return Err(traced(ConnectionError::SecondLocalGateway {
                    existing: existing.to_owned(),
                }));
            }
            local = Some(name);
        }
    }
    if connection.gateways.contains_key(connection.default_name()) {
        return Err(traced(ConnectionError::DuplicateGateway {
            path: path.to_owned(),
            name: connection.default_name().to_owned(),
        }));
    }
    Ok(())
}
pub fn save(root: &Path, connection: &GatewayConnection) -> Result<()> {
    checked(connection, &root.join(FILE))?;
    let path = root.join(FILE);
    let text = toml::to_string_pretty(connection).map_err(|source| {
        traced(ConnectionError::EncodeSetup {
            path: path.clone(),
            source,
        })
    })?;
    write_private(root, FILE, &text)
}
/// Have file `name` of the profile at `root` hold `text`, for its owner alone
/// and whole at every moment.
pub fn write_private(root: &Path, name: &str, text: &str) -> Result<()> {
    let path = root.join(name);
    private_root(root)?;
    // NamedTempFile is created owner-only (0600) before it is renamed into place.
    let mut file = tempfile::NamedTempFile::new_in(root).map_err(io(root))?;
    file.write_all(text.as_bytes()).map_err(io(&path))?;
    file.as_file().sync_all().map_err(io(&path))?;
    file.persist(&path)
        .map_err(|error| io(&path)(error.error))?;
    Ok(())
}
pub fn validate(target: &GatewayTarget) -> Result<()> {
    if let GatewayTarget::Ssh { endpoint } = target {
        endpoint_of(endpoint)?;
    }
    Ok(())
}
fn endpoint_of(endpoint: &str) -> Result<crate::transport::SshEndpoint> {
    crate::transport::parse_ssh_endpoint(endpoint).map_err(|source| {
        traced(ConnectionError::InvalidEndpoint {
            endpoint: endpoint.to_owned(),
            source,
        })
    })
}
/// Which gateway a client command reaches (GW-021, GW-025): an SSH endpoint
/// named for this one command (`--remote`), a gateway of the profile by its
/// name (`--gateway`), or else the profile's default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub remote: Option<String>,
    pub gateway: Option<String>,
}
impl From<Option<String>> for Selection {
    fn from(remote: Option<String>) -> Self {
        Self {
            remote,
            gateway: None,
        }
    }
}
/// An explicit `--remote` wins, then a gateway named with `--gateway`;
/// otherwise the profile's default. `None` means setup is required.
pub fn resolve(root: &Path, selection: impl Into<Selection>) -> Result<Option<GatewayTarget>> {
    let selection = selection.into();
    if let Some(endpoint) = selection.remote {
        let target = GatewayTarget::Ssh { endpoint };
        validate(&target)?;
        return Ok(Some(target));
    }
    let Some(connection) = load(root)? else {
        return match selection.gateway {
            // A name with no profile names nothing.
            Some(name) => Err(traced(ConnectionError::UnknownGateway {
                name,
                known: vec![],
            })),
            None => Ok(None),
        };
    };
    match selection.gateway {
        None => Ok(Some(connection.target)),
        Some(name) => match connection.named(&name) {
            Some(target) => Ok(Some(target.clone())),
            None => Err(traced(ConnectionError::UnknownGateway {
                name,
                known: connection.all().map(|(name, _)| name.to_owned()).collect(),
            })),
        },
    }
}
/// Like [`resolve`], but a missing setup is [`ConnectionError::NotConfigured`].
pub fn require(root: &Path, selection: impl Into<Selection>) -> Result<GatewayTarget> {
    resolve(root, selection)?.ok_or_else(|| traced(ConnectionError::NotConfigured))
}
/// Save `target` as the gateway called `name`, or as the default gateway
/// when `name` is `None` or the default's name, keeping the profile's
/// other gateways. The first gateway saved is the default, by `name`.
pub fn save_target(root: &Path, name: Option<&str>, target: GatewayTarget) -> Result<()> {
    if let Some(name) = name
        && !valid_gateway_name(name)
    {
        return Err(traced(ConnectionError::InvalidGatewayName {
            name: name.to_owned(),
        }));
    }
    let _held = held(root)?;
    let fresh = |target| {
        let mut connection = GatewayConnection::new(target);
        connection.name = name.map(str::to_owned);
        connection
    };
    let loaded = match load(root) {
        Ok(loaded) => loaded,
        // Setting up the default gateway again is how a damaged profile is
        // repaired, as it was before profiles named several. The damaged
        // file is copied beside the new one, under a name no earlier copy
        // holds, rather than lost. A file that could not be read at all is
        // not damaged, and stays.
        Err(error) if name.is_none() && damaged(&error) => {
            let kept = keep_damaged(root)?;
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                kept = %kept.display(),
                "replaced a damaged gateway profile"
            );
            None
        }
        Err(error) => return Err(error),
    };
    let connection = match loaded {
        None => fresh(target),
        Some(mut connection) => {
            match name {
                Some(name) if name != connection.default_name() => {
                    connection.gateways.insert(name.to_owned(), target);
                }
                _ => connection.target = target,
            }
            connection
        }
    };
    save(root, &connection)
}
/// Add `target` to the profile's gateways as `name`, which none has yet.
pub fn add_target(root: &Path, name: &str, target: GatewayTarget) -> Result<()> {
    let _held = held(root)?;
    let mut connection = load(root)?.ok_or_else(|| traced(ConnectionError::NotConfigured))?;
    if connection.all().any(|(taken, _)| taken == name) {
        return Err(traced(ConnectionError::NameTaken {
            name: name.to_owned(),
        }));
    }
    connection.gateways.insert(name.to_owned(), target);
    save(root, &connection)
}
/// [`save_target`] keeps each damaged profile it replaces as
/// `connection.toml.damaged-N`, the first N no earlier copy holds.
pub const DAMAGED: &str = "connection.toml.damaged";
const MAX_DAMAGED: u32 = 1000;
/// Copy the profile file to a new `DAMAGED-N`, never over an earlier copy.
fn keep_damaged(root: &Path) -> Result<PathBuf> {
    let path = root.join(FILE);
    let bytes = std::fs::read(&path).map_err(io(&path))?;
    // NamedTempFile is created owner-only (0600), like the profile.
    let mut file = tempfile::NamedTempFile::new_in(root).map_err(io(root))?;
    file.write_all(&bytes).map_err(io(&path))?;
    file.as_file().sync_all().map_err(io(&path))?;
    for n in 1..=MAX_DAMAGED {
        let kept = root.join(format!("{DAMAGED}-{n}"));
        match file.persist_noclobber(&kept) {
            Ok(_) => return Ok(kept),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                file = error.file;
            }
            Err(error) => return Err(io(&kept)(error.error)),
        }
    }
    Err(io(&path)(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("{MAX_DAMAGED} damaged copies are kept already; remove some"),
    )))
}
/// The profile file was read but does not hold a valid profile.
fn damaged(error: &ConnectionError) -> bool {
    matches!(
        error,
        ConnectionError::InvalidSetup { .. }
            | ConnectionError::InvalidEndpoint { .. }
            | ConnectionError::InvalidGatewayName { .. }
            | ConnectionError::SecondLocalGateway { .. }
            | ConnectionError::DuplicateGateway { .. }
    )
}
/// Make the gateway called `name` the default; the old default keeps its
/// name among the others.
pub fn make_default(root: &Path, name: &str) -> Result<()> {
    let _held = held(root)?;
    let mut connection = load(root)?.ok_or_else(|| traced(ConnectionError::NotConfigured))?;
    if name == connection.default_name() {
        return Ok(());
    }
    let Some(target) = connection.gateways.remove(name) else {
        return Err(unknown(&connection, name));
    };
    let old = std::mem::replace(&mut connection.target, target);
    let old_name = connection
        .name
        .replace(name.to_owned())
        .unwrap_or_else(|| a206_core::DEFAULT_GATEWAY_NAME.to_owned());
    connection.gateways.insert(old_name, old);
    save(root, &connection)
}
/// Remove the gateway called `name`, which is not the default. Host keys
/// stay in known_hosts, where other gateways on the same host may use them.
pub fn forget(root: &Path, name: &str) -> Result<()> {
    let _held = held(root)?;
    let mut connection = load(root)?.ok_or_else(|| traced(ConnectionError::NotConfigured))?;
    if name == connection.default_name() {
        return Err(traced(ConnectionError::RemovingDefault {
            name: name.to_owned(),
        }));
    }
    if connection.gateways.remove(name).is_none() {
        return Err(unknown(&connection, name));
    }
    save(root, &connection)
}
fn unknown(connection: &GatewayConnection, name: &str) -> ConnectionError {
    traced(ConnectionError::UnknownGateway {
        name: name.to_owned(),
        known: connection.all().map(|(name, _)| name.to_owned()).collect(),
    })
}

/// Connect with strict host checking and return the remote `agent206 --version`.
/// An untrusted host is [`ConnectionError::UnknownHost`]; review it with
/// [`scan_host_keys`] and [`trust_host_keys`].
pub async fn check_ssh(root: &Path, endpoint: &str) -> Result<String> {
    let host = endpoint_of(endpoint)?.host;
    let mut command = crate::transport::gateway_ssh_command(root, endpoint).map_err(|source| {
        traced(ConnectionError::InvalidEndpoint {
            endpoint: endpoint.to_owned(),
            source,
        })
    })?;
    // Fixed command text: OpenSSH executes remote arguments through a shell.
    command
        .arg("agent206 --version")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .map_err(|_| {
            traced(ConnectionError::TimedOut {
                operation: "SSH check",
                host: host.clone(),
            })
        })?
        .map_err(|source| {
            traced(ConnectionError::MissingTool {
                program: "ssh",
                source,
            })
        })?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(traced(
        if stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
            ConnectionError::HostKeyChanged { host }
        } else if stderr.contains("Host key verification failed") {
            ConnectionError::UnknownHost { host }
        } else if output.status.code() == Some(127) {
            ConnectionError::NotInstalled { host }
        } else {
            ConnectionError::Ssh {
                host,
                exit_code: output.status.code(),
                detail: tail(&stderr),
            }
        },
    ))
}
fn tail(text: &str) -> String {
    let text = text.trim();
    let start = text.len().saturating_sub(600);
    let start = (start..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len());
    text[start..].to_owned()
}
/// Check an SSH gateway. An untrusted host is not a failure here: its offered
/// keys come back for the user to compare out of band.
pub async fn probe(root: &Path, endpoint: &str) -> Result<GatewayProbe> {
    match check_ssh(root, endpoint).await {
        Ok(version) => Ok(GatewayProbe::Reachable { version }),
        Err(ConnectionError::UnknownHost { .. }) => Ok(GatewayProbe::Unverified {
            keys: scan_host_keys(endpoint).await?,
        }),
        Err(error) => Err(error),
    }
}
/// Trust the keys whose fingerprints the user verified, then check again. The
/// host is scanned afresh, so only a key it still offers with exactly one of
/// those fingerprints is recorded; a client never supplies a known_hosts entry.
pub async fn trust_fingerprints(
    root: &Path,
    endpoint: &str,
    fingerprints: &[String],
) -> Result<GatewayProbe> {
    let accepted: Vec<_> = scan_host_keys(endpoint)
        .await?
        .into_iter()
        .filter(|key| fingerprints.contains(&key.fingerprint))
        .collect();
    if accepted.is_empty() {
        return Err(traced(ConnectionError::FingerprintNotOffered {
            host: endpoint_of(endpoint)?.host,
        }));
    }
    trust_host_keys(root, &accepted)?;
    probe(root, endpoint).await
}
/// Confirm a target is usable before it is saved: an SSH gateway must answer
/// with a trusted host key.
pub async fn verify(root: &Path, target: &GatewayTarget) -> Result<()> {
    validate(target)?;
    if let GatewayTarget::Ssh { endpoint } = target {
        check_ssh(root, endpoint).await?;
    }
    Ok(())
}
/// Where OpenSSH will really connect for an endpoint, and the name it looks up
/// in known_hosts, after applying the user's ssh_config (`Host` aliases,
/// `HostName`, `Port`, `HostKeyAlias`).
#[derive(Debug, PartialEq, Eq)]
struct Resolved {
    hostname: String,
    port: u16,
    known_hosts_name: String,
}
fn resolve_ssh_config(host: &str, config: &str) -> Result<Resolved> {
    let mut hostname = None;
    let mut port = 22;
    let mut alias = None;
    for line in config.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let value = value.trim();
        match key {
            "hostname" => hostname = Some(value.to_owned()),
            "port" => port = value.parse().unwrap_or(22),
            "hostkeyalias" => alias = Some(value.to_owned()),
            "proxycommand" | "proxyjump" if value != "none" => {
                return Err(traced(ConnectionError::ProxiedHost {
                    host: host.to_owned(),
                }));
            }
            _ => {}
        }
    }
    let hostname = hostname.unwrap_or_else(|| host.to_owned());
    let known_hosts_name = alias.unwrap_or_else(|| {
        if port == 22 {
            hostname.clone()
        } else {
            format!("[{hostname}]:{port}")
        }
    });
    Ok(Resolved {
        hostname,
        port,
        known_hosts_name,
    })
}
/// Fetch the keys the endpoint's real host offers so the user can compare
/// fingerprints out of band. Entries are named for that host only: the name in
/// ssh-keyscan's output is ignored, so a scan cannot vouch for another host.
pub async fn scan_host_keys(endpoint: &str) -> Result<Vec<HostKey>> {
    let parsed = endpoint_of(endpoint)?;
    let mut config = crate::transport::ssh_config_command(endpoint).map_err(|source| {
        traced(ConnectionError::InvalidEndpoint {
            endpoint: endpoint.to_owned(),
            source,
        })
    })?;
    config.stdin(Stdio::null()).kill_on_drop(true);
    let output = run(config, "ssh", "SSH configuration", &parsed.host).await?;
    if !output.status.success() {
        return Err(traced(ConnectionError::Ssh {
            host: parsed.host,
            exit_code: output.status.code(),
            detail: tail(&String::from_utf8_lossy(&output.stderr)),
        }));
    }
    let resolved = resolve_ssh_config(&parsed.host, &String::from_utf8_lossy(&output.stdout))?;
    let mut command = tokio::process::Command::new("ssh-keyscan");
    command
        .args(["-T", "10", "-p"])
        .arg(resolved.port.to_string())
        .arg("--")
        .arg(&resolved.hostname)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = run(command, "ssh-keyscan", "host key scan", &parsed.host).await?;
    let keys = parse_host_keys(&String::from_utf8_lossy(&output.stdout))
        .into_iter()
        .filter_map(|key| {
            let blob = key.entry.split_whitespace().nth(2)?;
            Some(HostKey {
                entry: format!("{} {} {blob}", resolved.known_hosts_name, key.algorithm),
                ..key
            })
        })
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return Err(traced(ConnectionError::NoHostKeys { host: parsed.host }));
    }
    Ok(keys)
}
async fn run(
    mut command: tokio::process::Command,
    program: &'static str,
    operation: &'static str,
    host: &str,
) -> Result<std::process::Output> {
    tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .map_err(|_| {
            traced(ConnectionError::TimedOut {
                operation,
                host: host.to_owned(),
            })
        })?
        .map_err(|source| traced(ConnectionError::MissingTool { program, source }))
}
fn parse_host_keys(text: &str) -> Vec<HostKey> {
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (host, algorithm, blob) = (fields.next()?, fields.next()?, fields.next()?);
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(blob)
                .ok()?;
            let digest = Sha256::digest(decoded);
            Some(HostKey {
                algorithm: algorithm.to_owned(),
                fingerprint: format!(
                    "SHA256:{}",
                    base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
                ),
                entry: format!("{host} {algorithm} {blob}"),
            })
        })
        .collect()
}
/// Record host keys the user confirmed. Entries are rebuilt from parsed fields,
/// so a crafted scan cannot add options or extra lines to known_hosts.
pub fn trust_host_keys(root: &Path, keys: &[HostKey]) -> Result<()> {
    let mut lines = String::new();
    for key in keys {
        let parsed = parse_host_keys(&key.entry);
        if parsed.len() != 1 || parsed[0] != *key {
            return Err(traced(ConnectionError::HostKeyMismatch));
        }
        lines.push_str(&key.entry);
        lines.push('\n');
    }
    if lines.is_empty() {
        return Err(traced(ConnectionError::HostKeyMismatch));
    }
    let path = known_hosts(root);
    private_root(root)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(io(&path))?;
    file.write_all(lines.as_bytes()).map_err(io(&path))?;
    file.sync_all().map_err(io(&path))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn blob(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }
    #[test]
    fn setup_round_trips_and_rejects_unsafe_endpoints() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(load(root.path()).unwrap(), None);
        assert_eq!(resolve(root.path(), None).unwrap(), None);
        let endpoint = format!("ssh://u{}@gateway.test:2222", uuid::Uuid::new_v4().simple());
        let saved = GatewayConnection::new(GatewayTarget::Ssh {
            endpoint: endpoint.clone(),
        });
        save(root.path(), &saved).unwrap();
        assert_eq!(load(root.path()).unwrap(), Some(saved.clone()));
        assert_eq!(
            resolve(root.path(), Some(endpoint.clone())).unwrap(),
            Some(saved.target)
        );
        for bad in ["ssh://-oProxyCommand=x", "http://host", "ssh://u:p@host"] {
            let target = GatewayTarget::Ssh {
                endpoint: bad.into(),
            };
            assert!(save(root.path(), &GatewayConnection::new(target.clone())).is_err());
            assert!(resolve(root.path(), Some(bad.into())).is_err(), "{bad}");
        }
        // A hand-edited file is validated on load, not trusted.
        std::fs::write(
            root.path().join(FILE),
            "[target]\nkind = \"ssh\"\nendpoint = \"ssh://-evil\"\n",
        )
        .unwrap();
        assert!(load(root.path()).is_err());
    }
    #[test]
    fn host_key_names_follow_the_effective_ssh_configuration() {
        let alias = format!("lab{}", uuid::Uuid::new_v4().simple());
        let real = format!("{alias}.internal.test");
        let config = format!("user u\nhostname {real}\nport 2222\nproxycommand none\n");
        assert_eq!(
            resolve_ssh_config(&alias, &config).unwrap(),
            Resolved {
                hostname: real.clone(),
                port: 2222,
                known_hosts_name: format!("[{real}]:2222"),
            }
        );
        let config = format!("hostname {real}\nport 22\nhostkeyalias {alias}\n");
        assert_eq!(
            resolve_ssh_config(&alias, &config)
                .unwrap()
                .known_hosts_name,
            alias
        );
        for proxy in ["proxyjump bastion", "proxycommand nc %h %p"] {
            assert!(matches!(
                resolve_ssh_config(&alias, &format!("hostname {real}\n{proxy}\n")),
                Err(ConnectionError::ProxiedHost { .. })
            ));
        }
    }
    fn ssh(host: &str) -> GatewayTarget {
        GatewayTarget::Ssh {
            endpoint: format!("ssh://u{}@{host}.test", uuid::Uuid::new_v4().simple()),
        }
    }
    #[test]
    fn a_profile_keeps_named_gateways_beside_its_default() {
        let root = tempfile::tempdir().unwrap();
        let (lab, office) = (ssh("lab"), ssh("office"));
        // The first gateway saved is the default, under the name given.
        save_target(root.path(), Some("home"), GatewayTarget::Local).unwrap();
        save_target(root.path(), Some("lab"), lab.clone()).unwrap();
        save_target(root.path(), Some("office"), office.clone()).unwrap();
        let named = |name: &str| Selection {
            remote: None,
            gateway: Some(name.to_owned()),
        };
        assert_eq!(require(root.path(), None).unwrap(), GatewayTarget::Local);
        assert_eq!(
            require(root.path(), named("home")).unwrap(),
            GatewayTarget::Local
        );
        assert_eq!(require(root.path(), named("lab")).unwrap(), lab);
        assert_eq!(require(root.path(), named("office")).unwrap(), office);
        match require(root.path(), named("attic")) {
            Err(ConnectionError::UnknownGateway { name, known }) => {
                assert_eq!(name, "attic");
                assert_eq!(known, ["home", "lab", "office"]);
            }
            other => panic!("expected an unknown gateway, got {other:?}"),
        }
        // `--remote` names an endpoint for one command and wins.
        let elsewhere = ssh("elsewhere");
        let GatewayTarget::Ssh { endpoint } = &elsewhere else {
            unreachable!()
        };
        assert_eq!(
            require(root.path(), Some(endpoint.clone())).unwrap(),
            elsewhere
        );
        // Saving without a name replaces only the default.
        let moved = ssh("moved");
        save_target(root.path(), None, moved.clone()).unwrap();
        assert_eq!(require(root.path(), None).unwrap(), moved);
        assert_eq!(require(root.path(), named("home")).unwrap(), moved);
        assert_eq!(require(root.path(), named("lab")).unwrap(), lab);
        // Saving a name again replaces that gateway only.
        let lab2 = ssh("lab2");
        save_target(root.path(), Some("lab"), lab2.clone()).unwrap();
        assert_eq!(require(root.path(), named("lab")).unwrap(), lab2);
        assert_eq!(require(root.path(), named("office")).unwrap(), office);
    }
    #[test]
    fn a_gateway_is_added_only_under_a_name_none_has() {
        let root = tempfile::tempdir().unwrap();
        assert!(matches!(
            add_target(root.path(), "lab", ssh("lab")),
            Err(ConnectionError::NotConfigured)
        ));
        save_target(root.path(), Some("home"), GatewayTarget::Local).unwrap();
        let lab = ssh("lab");
        add_target(root.path(), "lab", lab.clone()).unwrap();
        for taken in ["home", "lab"] {
            assert!(matches!(
                add_target(root.path(), taken, ssh("other")),
                Err(ConnectionError::NameTaken { name }) if name == taken
            ));
        }
        assert!(matches!(
            add_target(root.path(), "Lab", ssh("other")),
            Err(ConnectionError::InvalidGatewayName { .. })
        ));
        let named = Selection {
            remote: None,
            gateway: Some("lab".into()),
        };
        assert_eq!(resolve(root.path(), named).unwrap(), Some(lab));
    }
    #[test]
    fn a_name_with_no_profile_names_nothing() {
        let root = tempfile::tempdir().unwrap();
        let selection = Selection {
            remote: None,
            gateway: Some("lab".into()),
        };
        assert!(matches!(
            resolve(root.path(), selection),
            Err(ConnectionError::UnknownGateway { known, .. }) if known.is_empty()
        ));
        assert_eq!(resolve(root.path(), None).unwrap(), None);
    }
    #[test]
    fn a_profile_runs_one_local_gateway_and_valid_names_only() {
        let root = tempfile::tempdir().unwrap();
        save_target(root.path(), None, GatewayTarget::Local).unwrap();
        assert!(matches!(
            save_target(root.path(), Some("second"), GatewayTarget::Local),
            Err(ConnectionError::SecondLocalGateway { existing }) if existing == "default"
        ));
        for bad in ["", "Lab", "lab box", "../lab", &"x".repeat(65)] {
            assert!(
                matches!(
                    save_target(root.path(), Some(bad), ssh("lab")),
                    Err(ConnectionError::InvalidGatewayName { .. })
                ),
                "{bad:?}"
            );
        }
        save_target(root.path(), Some(&"x".repeat(64)), ssh("lab")).unwrap();
        // A hand-edited file that repeats the default's name, holds two local
        // gateways or an unsafe endpoint is refused on load.
        for text in [
            "name = \"lab\"\n[target]\nkind = \"local\"\n[gateways.lab]\nkind = \"ssh\"\nendpoint = \"ssh://u@lab.test\"\n",
            "[target]\nkind = \"local\"\n[gateways.two]\nkind = \"local\"\n",
            "[target]\nkind = \"local\"\n[gateways.lab]\nkind = \"ssh\"\nendpoint = \"ssh://-evil\"\n",
            "[target]\nkind = \"local\"\n[gateways.\"Lab\"]\nkind = \"ssh\"\nendpoint = \"ssh://u@lab.test\"\n",
        ] {
            std::fs::write(root.path().join(FILE), text).unwrap();
            assert!(load(root.path()).is_err(), "{text}");
        }
    }
    #[test]
    fn setting_up_the_default_again_repairs_a_damaged_profile() {
        let root = tempfile::tempdir().unwrap();
        // Each recovery keeps its own copy; none overwrites an earlier one.
        for (n, text) in [
            "target = 7\n",
            "[target]\nkind = \"local\"\n[gateways.two]\nkind = \"local\"\n",
        ]
        .into_iter()
        .enumerate()
        {
            std::fs::write(root.path().join(FILE), text).unwrap();
            // A named gateway is not added to a profile that can't be read.
            assert!(save_target(root.path(), Some("lab"), ssh("lab")).is_err());
            assert_eq!(
                std::fs::read_to_string(root.path().join(FILE)).unwrap(),
                text
            );
            // Setting up the default replaces it and keeps the old file.
            save_target(root.path(), None, GatewayTarget::Local).unwrap();
            assert_eq!(
                load(root.path()).unwrap(),
                Some(GatewayConnection::new(GatewayTarget::Local))
            );
            assert_eq!(
                std::fs::read_to_string(root.path().join(format!("{DAMAGED}-{}", n + 1))).unwrap(),
                text
            );
        }
        assert_eq!(
            std::fs::read_to_string(root.path().join(format!("{DAMAGED}-1"))).unwrap(),
            "target = 7\n"
        );
    }
    #[cfg(unix)]
    #[test]
    fn an_unreadable_profile_is_not_taken_for_a_damaged_one() {
        let root = tempfile::tempdir().unwrap();
        // A directory where the file belongs cannot be read as one.
        std::fs::create_dir(root.path().join(FILE)).unwrap();
        assert!(matches!(
            save_target(root.path(), None, GatewayTarget::Local),
            Err(ConnectionError::Io { .. })
        ));
        assert!(root.path().join(FILE).is_dir());
        assert!(!root.path().join(format!("{DAMAGED}-1")).exists());
    }
    #[test]
    fn the_default_moves_and_is_never_forgotten() {
        let root = tempfile::tempdir().unwrap();
        let lab = ssh("lab");
        save_target(root.path(), None, GatewayTarget::Local).unwrap();
        save_target(root.path(), Some("lab"), lab.clone()).unwrap();
        assert!(matches!(
            forget(root.path(), "default"),
            Err(ConnectionError::RemovingDefault { name }) if name == "default"
        ));
        assert!(matches!(
            make_default(root.path(), "attic"),
            Err(ConnectionError::UnknownGateway { .. })
        ));
        make_default(root.path(), "lab").unwrap();
        let profile = load(root.path()).unwrap().unwrap();
        assert_eq!(
            profile.all().collect::<Vec<_>>(),
            [("lab", &lab), ("default", &GatewayTarget::Local)]
        );
        // Making the default the default changes nothing.
        make_default(root.path(), "lab").unwrap();
        assert_eq!(load(root.path()).unwrap().unwrap(), profile);
        forget(root.path(), "default").unwrap();
        assert_eq!(
            load(root.path())
                .unwrap()
                .unwrap()
                .all()
                .collect::<Vec<_>>(),
            [("lab", &lab)]
        );
        assert!(matches!(
            forget(root.path(), "default"),
            Err(ConnectionError::UnknownGateway { .. })
        ));
    }
    #[test]
    fn a_profile_with_one_gateway_reads_as_before() {
        // Profiles saved before named gateways have only `[target]`.
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path()).unwrap();
        std::fs::write(root.path().join(FILE), "[target]\nkind = \"local\"\n").unwrap();
        let profile = load(root.path()).unwrap().unwrap();
        assert_eq!(profile, GatewayConnection::new(GatewayTarget::Local));
        save(root.path(), &profile).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join(FILE)).unwrap(),
            "[target]\nkind = \"local\"\n"
        );
    }
    #[cfg(unix)]
    #[test]
    fn setup_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("profile");
        save(&root, &GatewayConnection::new(GatewayTarget::Local)).unwrap();
        let key = uuid::Uuid::new_v4().into_bytes();
        let keys = parse_host_keys(&format!("gateway.test ssh-ed25519 {}", blob(&key)));
        trust_host_keys(&root, &keys).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join(FILE)), 0o600);
        assert_eq!(mode(&known_hosts(&root)), 0o600);
    }
    #[test]
    fn host_keys_are_fingerprinted_and_only_exact_scans_are_trusted() {
        let root = tempfile::tempdir().unwrap();
        let key = uuid::Uuid::new_v4().into_bytes();
        let scan = format!(
            "# gateway.test:22 SSH-2.0\n[gateway.test]:2222 ssh-ed25519 {}\nnot a key\n",
            blob(&key)
        );
        let keys = parse_host_keys(&scan);
        assert_eq!(keys.len(), 1);
        let expected = format!(
            "SHA256:{}",
            base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(key))
        );
        assert_eq!(keys[0].fingerprint, expected);
        let mut forged = keys[0].clone();
        forged
            .entry
            .push_str("\n@cert-authority * ssh-ed25519 AAAA");
        assert!(trust_host_keys(root.path(), &[forged]).is_err());
        let mut mismatched = keys[0].clone();
        mismatched.fingerprint = "SHA256:other".into();
        assert!(trust_host_keys(root.path(), &[mismatched]).is_err());
        assert!(!known_hosts(root.path()).exists());
        trust_host_keys(root.path(), &keys).unwrap();
        assert_eq!(
            std::fs::read_to_string(known_hosts(root.path())).unwrap(),
            format!("{}\n", keys[0].entry)
        );
    }
}
