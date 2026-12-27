//! Explicit process ownership for multi-instance local and SSH Joshua servers.
//!
//! No `pkill`, no `sh -c` with untrusted arguments, and no hardcoded model catalog.
//! Each configured [`JoshuaInstanceConfig`] launches `joshua serve --model-dir <dir>`
//! and exposes live inventory and load/unload through Joshua's HTTP API.

pub mod client;

#[cfg(unix)]
pub use a206_joshua::EmbeddedHandle;
#[cfg(not(unix))]
#[derive(Clone)]
pub struct EmbeddedHandle(std::convert::Infallible);

use a206_core::{
    ErrorKind, Id, JoshuaBackend, JoshuaHost, JoshuaHostBackends, JoshuaInstanceConfig,
    JoshuaModelInfo, JoshuaOptionCatalog, JoshuaRunState, JoshuaServeOptions, MANAGED_JOSHUA_FLAGS,
    MIN_JOSHUA_PORT, ProviderConfig,
};
use client::JoshuaClient;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};

const VALID_DEVICES: &[&str] = &["auto", "cpu", "metal", "cuda", "opencl", "vulkan", "sycl"];
/// Joshua's `--expert-placement` values, including its aliases
/// (`gpu`/`vram` for `device`, `cpu`/`ram` for `host`).
const VALID_EXPERT_PLACEMENTS: &[&str] = &["auto", "device", "gpu", "vram", "host", "cpu", "ram"];
const JOSHUA_REPO_URL: &str = "https://github.com/rexlunae/joshua";

#[derive(Debug, thiserror::Error)]
pub enum JoshuaError {
    #[error("HOME is unavailable")]
    NoHome,
    #[error("stop the current managed process before changing or removing it")]
    AlreadyRunning,
    #[error("cannot stop or update an externally-started Joshua server")]
    ExternalProcess,
    #[error("Joshua instance was not found")]
    NotFound,
    #[error("provide a valid name, models directory, and unprivileged port (1025..=65535)")]
    InvalidRequest,
    #[error("unsupported Joshua device '{device}'")]
    InvalidDevice { device: String },
    #[error("unsupported Joshua expert placement '{placement}' (expected auto, device or host)")]
    InvalidExpertPlacement { placement: String },
    #[error("invalid worker address '{worker}' (expected host:port)")]
    InvalidWorker { worker: String },
    #[error("'--{name}' is not a joshua serve flag name")]
    InvalidFlag { name: String },
    #[error("'--{name}' is set by Agent 206 itself; use the instance's own setting")]
    ManagedFlag { name: String },
    #[error(
        "the value of '--{name}' has a quote, backslash, '$', backtick or line break, which cannot be passed to a Joshua over SSH"
    )]
    RemoteFlagValue { name: String },
    #[error("a value of '--{name}' has a NUL character")]
    FlagValue { name: String },
    #[error("invalid models directory '{dir}'")]
    InvalidModelsDir { dir: String },
    #[error("API port {port} is already in use")]
    PortInUse {
        port: u16,
        #[source]
        source: std::io::Error,
    },
    #[error("API port {port} is already assigned to another Joshua instance")]
    PortConflict { port: u16 },
    #[error("invalid SSH destination")]
    Endpoint(#[from] crate::transport::SshEndpointError),
    #[error("model file is missing or unreadable")]
    MissingModel(#[source] std::io::Error),
    #[error("model file escapes the configured models directory")]
    ModelEscapes,
    #[error("cannot delete a model while it is loaded; unload it first")]
    ModelLoaded,
    #[error("could not open or create models directory")]
    ModelsDirectory(#[source] std::io::Error),
    #[error("could not open joshua log file")]
    Log(#[source] std::io::Error),
    #[error("could not start Joshua")]
    Spawn(#[source] std::io::Error),
    #[error("could not check the managed process")]
    Wait(#[source] std::io::Error),
    #[error("could not stop the managed process")]
    Stop(#[source] std::io::Error),
    #[error("Joshua exited before becoming ready: {detail}")]
    StartupExited { detail: String },
    #[error("Joshua did not answer /v1/models before the startup deadline")]
    StartupTimeout,
    #[error("the GPU probe did not finish in time")]
    ProbeTimeout,
    #[error(
        "the new joshua build ({build}) does not run (exit status {}): {detail}",
        .status.map_or_else(|| "none".to_owned(), |code| code.to_string())
    )]
    InstalledUnusable {
        build: String,
        status: Option<i32>,
        /// The end of what the failed `joshua --version` printed, such as
        /// the loader naming a missing CUDA library.
        detail: String,
    },
    #[error(
        "could not check the new joshua build over SSH (exit status {}): {detail}",
        .status.map_or_else(|| "none".to_owned(), |code| code.to_string())
    )]
    VerifyInconclusive {
        status: Option<i32>,
        /// The end of what ssh and the check printed, such as ssh's reason.
        detail: String,
    },
    #[error("Joshua API error")]
    Api(#[from] client::JoshuaApiError),
    #[error("install or update command failed with exit status {status}")]
    DeployFailed { status: i32 },
    #[error("could not run remote or local command")]
    CommandIo(#[source] std::io::Error),
    #[error("an embedded Joshua runs on the local gateway host only")]
    EmbeddedHost,
    #[error(
        "an embedded Joshua cannot use a vault-credentialed API token; run it as a process instead"
    )]
    EmbeddedCredential,
    #[error("an embedded Joshua is built into Agent 206; there is no binary to install or update")]
    EmbeddedInstall,
    #[cfg(not(unix))]
    #[error("an embedded Joshua is not supported on this platform")]
    EmbeddedUnsupported,
    #[cfg(unix)]
    #[error("the embedded Joshua server failed")]
    Embedded(#[from] a206_joshua::EmbeddedError),
    #[error("the settings for serving Joshua to outside tools cannot be used")]
    Exposure(#[from] a206_core::JoshuaExposureError),
    #[error("the certificate for serving Joshua to outside tools could not be prepared")]
    ExposureTls(#[source] crate::web::tls::TlsError),
}

impl crate::error::Classified for JoshuaError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::AlreadyRunning
            | Self::ExternalProcess
            | Self::PortInUse { .. }
            | Self::PortConflict { .. }
            | Self::ModelLoaded => ErrorKind::Conflict,
            Self::NotFound => ErrorKind::NotFound,
            Self::InvalidRequest
            | Self::InvalidDevice { .. }
            | Self::InvalidExpertPlacement { .. }
            | Self::InvalidWorker { .. }
            | Self::InvalidFlag { .. }
            | Self::ManagedFlag { .. }
            | Self::RemoteFlagValue { .. }
            | Self::FlagValue { .. }
            | Self::InvalidModelsDir { .. }
            | Self::Endpoint(_)
            | Self::ModelEscapes
            | Self::EmbeddedHost
            | Self::EmbeddedCredential
            | Self::EmbeddedInstall
            | Self::Exposure(_) => ErrorKind::InvalidRequest,
            Self::ExposureTls(err) => return crate::error::classify(err),
            Self::MissingModel(_) => return None,
            Self::Api(err) => return crate::error::classify(err),
            #[cfg(unix)]
            Self::Embedded(err) => err.kind(),
            #[cfg(not(unix))]
            Self::EmbeddedUnsupported => ErrorKind::Unavailable,
            Self::StartupTimeout | Self::ProbeTimeout => ErrorKind::Timeout,
            Self::NoHome
            | Self::ModelsDirectory(_)
            | Self::Log(_)
            | Self::Spawn(_)
            | Self::Wait(_)
            | Self::Stop(_)
            | Self::StartupExited { .. }
            | Self::DeployFailed { .. }
            | Self::InstalledUnusable { .. }
            | Self::VerifyInconclusive { .. }
            | Self::CommandIo(_) => ErrorKind::Unavailable,
        })
    }
}

pub type Result<T, E = JoshuaError> = std::result::Result<T, E>;

/// Detected `joshua` binary metadata on a host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BinaryDetection {
    pub installed_version: Option<String>,
    pub binary_path: Option<String>,
}

/// What a gateway-owned instance runs as: a child process or an engine
/// embedded in this gateway process.
enum ManagedKind {
    Child {
        child: Child,
        /// Kept open for SSH instances so closing stdin signals the remote supervisor
        /// to terminate its exact owned `joshua` PID without touching other servers.
        stdin: Option<tokio::process::ChildStdin>,
    },
    /// A Joshua engine hosted in this process; no OS process of its own.
    #[cfg(unix)]
    Embedded(a206_joshua::EmbeddedServer),
}

struct ManagedProcess {
    kind: ManagedKind,
    label: String,
    #[allow(dead_code)]
    port: u16,
    /// Unique monotonic launch token so a stale startup rollback can never
    /// stop or overwrite a replacement process started for the same instance.
    generation: u64,
}

/// Owns all gateway-spawned Joshua processes (both multi-instance and legacy single-model).
#[derive(Default)]
pub struct Manager {
    processes: HashMap<Id, ManagedProcess>,
    legacy_id: Option<Id>,
    next_generation: u64,
}

/// Default local `~/models` directory.
pub fn models_directory() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").ok_or(JoshuaError::NoHome)?).join("models"))
}

/// Resolve a configured `models_dir` string on the local host (expanding leading `~`).
pub fn resolve_local_models_dir(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    validate_models_dir(trimmed)?;
    if trimmed == "~" {
        return Ok(PathBuf::from(
            std::env::var_os("HOME").ok_or(JoshuaError::NoHome)?,
        ));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return Ok(PathBuf::from(std::env::var_os("HOME").ok_or(JoshuaError::NoHome)?).join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

/// Validate a `models_dir` string so it is safe for both local paths and SSH invocation.
pub fn validate_models_dir(dir: &str) -> Result<()> {
    let dir = dir.trim();
    if dir.is_empty() || dir.starts_with('-') {
        return Err(JoshuaError::InvalidModelsDir {
            dir: dir.to_owned(),
        });
    }
    let allowed = dir
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '~' | '.' | '_' | '-'));
    let has_traversal = dir.split('/').any(|seg| seg == "..");
    let bad_tilde = dir.contains('~') && dir != "~" && !dir.starts_with("~/");
    if !allowed || has_traversal || bad_tilde {
        return Err(JoshuaError::InvalidModelsDir {
            dir: dir.to_owned(),
        });
    }
    Ok(())
}

/// Convert a validated `models_dir` to a remote shell-safe path expression (`$HOME/...` or literal).
fn remote_models_dir_expr(dir: &str) -> String {
    let trimmed = dir.trim();
    if trimmed == "~" {
        "$HOME".to_owned()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("$HOME/{rest}")
    } else {
        trimmed.to_owned()
    }
}

/// Validate a single filename (legacy single-model launch).
fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Validate serve options before saving or spawning.
pub fn validate_serve_options(opts: &JoshuaServeOptions) -> Result<()> {
    if let Some(device) = opts
        .device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !VALID_DEVICES.contains(&device)
    {
        return Err(JoshuaError::InvalidDevice {
            device: device.to_owned(),
        });
    }
    if let Some(placement) = opts
        .expert_placement
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !VALID_EXPERT_PLACEMENTS.contains(&placement)
    {
        return Err(JoshuaError::InvalidExpertPlacement {
            placement: placement.to_owned(),
        });
    }
    if let Some(parser) = opts
        .tool_call_parser
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && (parser.starts_with('-')
            || !parser
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
    {
        return Err(JoshuaError::InvalidRequest);
    }
    for worker in &opts.workers {
        let w = worker.trim();
        if w.is_empty()
            || w.starts_with('-')
            || !w.contains(':')
            || !w
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '[' | ']'))
        {
            return Err(JoshuaError::InvalidWorker {
                worker: worker.clone(),
            });
        }
    }
    for flag in opts.flag_list() {
        let name = flag.name.as_str();
        if name.is_empty()
            || name.starts_with('-')
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(JoshuaError::InvalidFlag {
                name: flag.name.clone(),
            });
        }
        if MANAGED_JOSHUA_FLAGS.contains(&name) {
            return Err(JoshuaError::ManagedFlag {
                name: flag.name.clone(),
            });
        }
        if flag.values.iter().any(|value| value.contains('\0')) {
            return Err(JoshuaError::FlagValue {
                name: flag.name.clone(),
            });
        }
    }
    Ok(())
}

/// Whether a flag value can be passed through the remote supervisor's
/// `sh -c '...'` command, which double-quotes each argument inside a
/// single-quoted script.
fn remote_safe(value: &str) -> bool {
    !value.contains(['\'', '"', '$', '`', '\\', '\n', '\r'])
}

/// Every `joshua serve` flag and joshua cargo feature of the embedded
/// engine, from Joshua's own option catalog; empty where there is no
/// embedded engine.
pub fn option_catalog() -> JoshuaOptionCatalog {
    #[cfg(unix)]
    {
        a206_joshua::option_catalog()
    }
    #[cfg(not(unix))]
    {
        JoshuaOptionCatalog::default()
    }
}

/// Validate a [`JoshuaInstanceConfig`] before saving or starting.
pub fn validate_instance_config(config: &JoshuaInstanceConfig) -> Result<()> {
    if config.name.trim().is_empty() || config.local_port < MIN_JOSHUA_PORT {
        return Err(JoshuaError::InvalidRequest);
    }
    validate_models_dir(&config.models_dir)?;
    validate_serve_options(&config.options)?;
    if let JoshuaHost::Ssh {
        endpoint,
        remote_port,
    } = &config.host
    {
        if *remote_port < MIN_JOSHUA_PORT {
            return Err(JoshuaError::InvalidRequest);
        }
        // Validate SSH destination syntax using Agent 206's transport validator.
        let _ = crate::transport::ssh_command(endpoint)?;
        if let Some(flag) = config
            .options
            .flag_list()
            .iter()
            .find(|flag| !flag.values.iter().all(|value| remote_safe(value)))
        {
            return Err(JoshuaError::RemoteFlagValue {
                name: flag.name.clone(),
            });
        }
    }
    if let Some(expose) = &config.expose {
        // Only an engine in this process has a router the gateway can serve
        // on another listener; a separate process serves its own.
        if !config.embedded {
            return Err(a206_core::JoshuaExposureError::NotEmbedded.into());
        }
        expose.validate()?;
    }
    if config.embedded {
        // The engine runs in this gateway process: there is no SSH account to
        // embed it on, and no vault-brokered token can be handed to an
        // in-process server without reading the secret into our memory.
        if !matches!(config.host, JoshuaHost::Local) {
            return Err(JoshuaError::EmbeddedHost);
        }
        if config.credential.is_some() {
            return Err(JoshuaError::EmbeddedCredential);
        }
        if let Some(worker) = config
            .options
            .workers
            .iter()
            .find(|worker| !worker.trim().is_empty())
        {
            return Err(JoshuaError::InvalidWorker {
                worker: worker.trim().to_owned(),
            });
        }
        // The embedded engine parses the flags with Joshua's own definition:
        // an unknown flag, a bad value or a GPU this build lacks is refused
        // when the instance is saved, not when it starts.
        #[cfg(unix)]
        a206_joshua::check(config)?;
        #[cfg(not(unix))]
        return Err(JoshuaError::EmbeddedUnsupported);
    }
    // A daemon's flags are checked with the same definition where this
    // build carries it, so a value Joshua refuses is refused on save.
    #[cfg(unix)]
    if !config.embedded {
        a206_joshua::check_daemon(config)?;
    }
    Ok(())
}

/// Build the argv list for `joshua serve --model-dir ...` (used for both local and SSH).
fn build_serve_args(
    models_dir_arg: &str,
    bind_port: u16,
    options: &JoshuaServeOptions,
) -> Vec<String> {
    let mut args = vec![
        "serve".to_owned(),
        "--model-dir".to_owned(),
        models_dir_arg.to_owned(),
        "--addr".to_owned(),
        format!("127.0.0.1:{bind_port}"),
    ];
    args.extend(options.serve_flags());
    args
}

/// Where the CUDA toolkit's compiler usually lives when it is not on `PATH`.
const CUDA_BIN: &str = "/usr/local/cuda/bin:/opt/cuda/bin";
/// Where the CUDA runtime libraries a CUDA build links usually live when the
/// host's loader is not configured for them.
const CUDA_LIB: &str = "/usr/local/cuda/lib64:/opt/cuda/lib64";

/// The `PATH` a local `cargo install` runs with: the host's own `PATH` behind
/// `~/.cargo/bin` (a gateway started outside a login shell does not have it)
/// and, for a CUDA build, the CUDA toolkit's directory.
fn local_install_path(home: &Path, cuda: bool) -> std::ffi::OsString {
    let mut path = home.join(".cargo/bin").into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    if cuda {
        path.push(":");
        path.push(CUDA_BIN);
    }
    path
}

/// The name of a build with `backends`: its sorted feature names, or `cpu`.
fn build_key(backends: &[JoshuaBackend]) -> String {
    let mut features: Vec<&str> = backends.iter().map(|b| b.feature()).collect();
    features.sort_unstable();
    features.dedup();
    if features.is_empty() {
        "cpu".to_owned()
    } else {
        features.join("-")
    }
}

/// Each build installs under its own Cargo root, relative to `$HOME`, so two
/// instances on one host account never replace each other's executable.
fn build_root(backends: &[JoshuaBackend]) -> String {
    format!("{}/{}", a206_core::JOSHUA_BUILDS_DIR, build_key(backends))
}

/// The shell lines that set up `PATH` (and, for CUDA, the loader path) for a
/// remote command running `build`, or any `joshua` on the account when the
/// instance was installed before builds had their own roots.
fn remote_env(build: Option<&[JoshuaBackend]>) -> String {
    let Some(backends) = build else {
        return "export PATH=\"$HOME/.cargo/bin:$PATH\"; ".to_owned();
    };
    let mut env = format!(
        "export PATH=\"$HOME/{}/bin:$HOME/.cargo/bin:$PATH\"; ",
        build_root(backends)
    );
    if backends.contains(&JoshuaBackend::Cuda) {
        env.push_str(&format!(
            "export LD_LIBRARY_PATH=\"${{LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}}{CUDA_LIB}\"; "
        ));
    }
    env
}

/// Whether two hosts are the same installation account: what one installed,
/// the other runs. A different forwarded port is the same account.
pub fn same_account(a: &JoshuaHost, b: &JoshuaHost) -> bool {
    match (a, b) {
        (JoshuaHost::Local, JoshuaHost::Local) => true,
        (JoshuaHost::Ssh { endpoint: x, .. }, JoshuaHost::Ssh { endpoint: y, .. }) => {
            // Compare what SSH connects to, not the spelling: a trailing
            // slash names the same account. Unparsable ones compare as text.
            let parse = |e: &str| {
                crate::transport::parse_ssh_endpoint(e)
                    .ok()
                    .map(|p| (p.user, p.host.to_ascii_lowercase(), p.port))
            };
            match (parse(x), parse(y)) {
                (Some(a), Some(b)) => a == b,
                _ => x == y,
            }
        }
        _ => false,
    }
}

/// The build an instance launches: the one it installed, else an existing
/// build matching what it would install (`preferred`), else none, which
/// means any `joshua` on the account as before builds had their own roots.
/// Over SSH a preferred build is only put first on `PATH`, so a missing one
/// falls through to the account's `joshua`.
pub fn launch_build(
    host: &JoshuaHost,
    installed: Option<&[JoshuaBackend]>,
    preferred: Option<Vec<JoshuaBackend>>,
) -> Option<Vec<JoshuaBackend>> {
    if let Some(installed) = installed {
        return Some(installed.to_vec());
    }
    let preferred = preferred?;
    match host {
        JoshuaHost::Ssh { .. } => Some(preferred),
        JoshuaHost::Local => resolve_local_joshua_binary(Some(&preferred))
            .is_file()
            .then_some(preferred),
    }
}

/// Give a local command running `build` the CUDA loader path it may need.
fn local_env(command: &mut Command, build: Option<&[JoshuaBackend]>) {
    if build.is_some_and(|b| b.contains(&JoshuaBackend::Cuda)) {
        let path = match std::env::var("LD_LIBRARY_PATH") {
            Ok(existing) if !existing.is_empty() => format!("{existing}:{CUDA_LIB}"),
            _ => CUDA_LIB.to_owned(),
        };
        command.env("LD_LIBRARY_PATH", path);
    }
}

/// Resolve the local `joshua` executable: the instance's own build when it
/// has one, otherwise `PATH` or `$HOME/.cargo/bin/joshua`.
fn resolve_local_joshua_binary(build: Option<&[JoshuaBackend]>) -> PathBuf {
    if let (Some(backends), Some(home)) = (build, std::env::var_os("HOME")) {
        return PathBuf::from(home)
            .join(build_root(backends))
            .join("bin")
            .join("joshua");
    }
    if let Some(found) = find_in_path("joshua") {
        return PathBuf::from(found);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let cargo_bin = PathBuf::from(home)
            .join(".cargo")
            .join("bin")
            .join("joshua");
        if cargo_bin.is_file() {
            return cargo_bin;
        }
    }
    PathBuf::from("joshua")
}

/// Build the local `Command` for `joshua serve --model-dir ...`.
fn build_local_serve_command(
    models_dir_arg: &str,
    bind_port: u16,
    options: &JoshuaServeOptions,
    clear_api_key: bool,
    build: Option<&[JoshuaBackend]>,
) -> Command {
    let args = build_serve_args(models_dir_arg, bind_port, options);
    let mut cmd = Command::new(resolve_local_joshua_binary(build));
    cmd.args(args);
    local_env(&mut cmd, build);
    if clear_api_key {
        // Prevent an ambient JOSHUA_API_KEY in the gateway's environment from
        // enabling auth on an unauthenticated managed server.
        cmd.env_remove("JOSHUA_API_KEY");
    }
    // The gateway owns what these would set (a startup model, TLS on the
    // loopback port its plain-HTTP client probes), so its own environment
    // must not set them for the child.
    for name in INHERITED_MANAGED_ENV {
        cmd.env_remove(name);
    }
    apply_local_prefill_chunk_default(
        &mut cmd,
        options,
        std::env::var_os("JOSHUA_PREFILL_CHUNK").as_deref(),
    );
    cmd
}

/// Supply Agent 206's default `JOSHUA_PREFILL_CHUNK` to an external local
/// daemon only when neither the instance's flags nor the host environment
/// already specifies one, so operator-configured `JOSHUA_PREFILL_CHUNK`
/// survives restarts.
fn apply_local_prefill_chunk_default(
    cmd: &mut Command,
    options: &JoshuaServeOptions,
    host_env: Option<&std::ffi::OsStr>,
) {
    if !options.has_flag("prefill-chunk")
        && host_env.is_none_or(|v| v.to_string_lossy().trim().is_empty())
    {
        cmd.env(
            "JOSHUA_PREFILL_CHUNK",
            a206_core::DEFAULT_JOSHUA_PREFILL_CHUNK.to_string(),
        );
    }
}

/// `JOSHUA_*` variables of managed flags that a launch never passes, so an
/// ambient value would otherwise reach the server.
const INHERITED_MANAGED_ENV: [&str; 3] = ["JOSHUA_MODEL_PATH", "JOSHUA_TLS_CERT", "JOSHUA_TLS_KEY"];

/// Build the remote POSIX shell supervisor for SSH `joshua serve`.
///
/// Sets `PATH` to the instance's build (matching `detect_binary` and `install_or_update`),
/// runs `joshua` in the background, and waits for stdin EOF so closing the SSH control
/// channel (or a dropped connection) sends `SIGTERM` to this exact owned PID.
fn build_remote_serve_command(
    remote_dir: &str,
    args: &[String],
    clear_api_key: bool,
    build: Option<&[JoshuaBackend]>,
) -> String {
    let joined = args
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let env_prefix = format!(
        "unset {}; ",
        clear_api_key
            .then_some("JOSHUA_API_KEY")
            .into_iter()
            .chain(INHERITED_MANAGED_ENV)
            .collect::<Vec<_>>()
            .join(" ")
    );
    let env = remote_env(build);
    let default_chunk = a206_core::DEFAULT_JOSHUA_PREFILL_CHUNK;
    // Fallback to Agent 206's default prefill chunk only when the remote host
    // has no non-empty JOSHUA_PREFILL_CHUNK; an explicit `--prefill-chunk` in
    // `joined` still takes precedence over the environment variable.
    format!(
        "sh -c '\
         {env}{env_prefix}\
         export JOSHUA_PREFILL_CHUNK=\"${{JOSHUA_PREFILL_CHUNK:-{default_chunk}}}\"; \
         mkdir -p \"{remote_dir}\" || exit; \
         joshua {joined} </dev/null & \
         pid=$!; \
         trap \"kill $pid 2>/dev/null; wait $pid 2>/dev/null\" INT TERM HUP EXIT; \
         cat >/dev/null; \
         kill $pid 2>/dev/null; \
         wait $pid 2>/dev/null'"
    )
}

/// Build an SSH `Command` with optional `-L` forwarding preceding the destination.
fn build_ssh_command(
    endpoint: &str,
    forward: Option<(u16, u16)>,
    remote_cmd: &str,
) -> Result<Command> {
    let base = crate::transport::ssh_command(endpoint)?;
    let original: Vec<std::ffi::OsString> =
        base.as_std().get_args().map(ToOwned::to_owned).collect();
    let mut command = Command::new("ssh");
    if let Some((local_port, remote_port)) = forward {
        command.args([
            "-o",
            "ExitOnForwardFailure=yes",
            "-L",
            &format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"),
        ]);
    }
    command.args(original);
    command.arg(remote_cmd);
    Ok(command)
}

impl Manager {
    /// Whether any legacy single-model process is running.
    pub fn is_running(&self) -> bool {
        self.legacy_id
            .is_some_and(|id| self.processes.contains_key(&id))
    }

    /// Whether a specific instance has a gateway-owned running process.
    pub fn is_instance_running(&self, id: Id) -> bool {
        self.processes.contains_key(&id)
    }

    /// Poll a managed instance; returns its owning pid while it is alive.
    ///
    /// For a child process that is the child's pid (a child that has exited is
    /// removed); for an embedded server it is this gateway's own pid while the
    /// server task is still serving, `None` once it has ended.
    pub fn check_instance(&mut self, id: Id) -> Result<Option<u32>> {
        let Some(proc) = self.processes.get_mut(&id) else {
            return Ok(None);
        };
        let alive = match &mut proc.kind {
            ManagedKind::Child { child, .. } => {
                match child.try_wait().map_err(JoshuaError::Wait)? {
                    Some(_status) => None,
                    None => child.id(),
                }
            }
            // An embedded server is gone when its task finished (an accept
            // error, or an abort); like an exited child it is forgotten then.
            #[cfg(unix)]
            ManagedKind::Embedded(server) => server.is_alive().then_some(std::process::id()),
        };
        if alive.is_none() {
            self.processes.remove(&id);
            if self.legacy_id == Some(id) {
                self.legacy_id = None;
            }
        }
        Ok(alive)
    }

    /// Return the active launch generation for `id`, if a managed process is tracked.
    pub fn current_generation(&self, id: Id) -> Option<u64> {
        self.processes.get(&id).map(|proc| proc.generation)
    }

    /// Poll `try_wait` on `id` only if its tracked process matches `generation`.
    pub fn check_instance_generation(&mut self, id: Id, generation: u64) -> Result<Option<u32>> {
        if self.current_generation(id) != Some(generation) {
            return Ok(None);
        }
        self.check_instance(id)
    }

    /// Clone the in-process dispatch handle for a running embedded instance.
    pub fn embedded_handle(&self, id: Id) -> Option<EmbeddedHandle> {
        #[cfg(unix)]
        {
            match &self.processes.get(&id)?.kind {
                ManagedKind::Embedded(server) if server.is_alive() => Some(server.handle()),
                _ => None,
            }
        }
        #[cfg(not(unix))]
        {
            let _ = id;
            None
        }
    }

    /// Start a configured multi-model Joshua instance (`joshua serve --model-dir ...`).
    /// Returns `(pid, generation)` where `generation` uniquely identifies this launch.
    pub async fn start_instance(
        &mut self,
        config: &JoshuaInstanceConfig,
        build: Option<&[JoshuaBackend]>,
        root: &Path,
    ) -> Result<(u32, u64)> {
        validate_instance_config(config)?;
        if self.check_instance(config.id)?.is_some() {
            return Err(JoshuaError::AlreadyRunning);
        }
        if config.embedded {
            // The engine runs in this process with direct in-process router
            // dispatch (zero loopback TCP socket bound unless `expose` is used).
            #[cfg(unix)]
            {
                let dir = resolve_local_models_dir(&config.models_dir)?;
                let server = a206_joshua::EmbeddedServer::start(config, &dir)
                    .await
                    .map_err(JoshuaError::Embedded)?;
                self.next_generation = self.next_generation.wrapping_add(1);
                let generation = self.next_generation;
                self.processes.insert(
                    config.id,
                    ManagedProcess {
                        kind: ManagedKind::Embedded(server),
                        label: config.name.clone(),
                        port: config.local_port,
                        generation,
                    },
                );
                return Ok((std::process::id(), generation));
            }
            #[cfg(not(unix))]
            {
                return Err(JoshuaError::EmbeddedUnsupported);
            }
        }
        // Reserve-check the local port so we never claim an unrelated running service.
        let probe = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, config.local_port))
            .map_err(|source| JoshuaError::PortInUse {
                port: config.local_port,
                source,
            })?;

        let is_ssh = matches!(config.host, JoshuaHost::Ssh { .. });
        let clear_api_key = config.credential.is_none();
        drop(probe);
        let mut command = match &config.host {
            JoshuaHost::Local => {
                let dir = resolve_local_models_dir(&config.models_dir)?;
                std::fs::create_dir_all(&dir).map_err(JoshuaError::ModelsDirectory)?;
                let dir_str = dir.to_string_lossy().into_owned();
                build_local_serve_command(
                    &dir_str,
                    config.local_port,
                    &config.options,
                    clear_api_key,
                    build,
                )
            }
            JoshuaHost::Ssh {
                endpoint,
                remote_port,
            } => {
                let remote_dir = remote_models_dir_expr(&config.models_dir);
                let args = build_serve_args(&remote_dir, *remote_port, &config.options);
                let remote_cmd =
                    build_remote_serve_command(&remote_dir, &args, clear_api_key, build);
                build_ssh_command(
                    endpoint,
                    Some((config.local_port, *remote_port)),
                    &remote_cmd,
                )?
            }
        };

        let log_path = root.join(format!("joshua-{}.log", config.id.simple()));
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .map_err(JoshuaError::Log)?;

        let mut child = command
            .stdin(if is_ssh {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(log.try_clone().map_err(JoshuaError::Log)?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .map_err(JoshuaError::Spawn)?;
        let stdin = child.stdin.take();
        let pid = child.id().unwrap_or_default();
        self.next_generation = self.next_generation.wrapping_add(1);
        let generation = self.next_generation;
        self.processes.insert(
            config.id,
            ManagedProcess {
                kind: ManagedKind::Child { child, stdin },
                label: config.name.clone(),
                port: config.local_port,
                generation,
            },
        );
        Ok((pid, generation))
    }

    /// Stop a gateway-owned Joshua instance only if it still matches `generation`.
    /// Returns `Ok(true)` if the matching generation was stopped.
    pub async fn stop_instance_if_generation(&mut self, id: Id, generation: u64) -> Result<bool> {
        if self.current_generation(id) != Some(generation) {
            return Ok(false);
        }
        self.stop_instance(id).await
    }

    /// Serve a running embedded instance to outside tools as its settings
    /// say (INT-113), every request's key checked by `check`. `None` when
    /// the instance has no exposure or is not running embedded here.
    #[cfg(unix)]
    pub async fn expose_instance(
        &mut self,
        config: &JoshuaInstanceConfig,
        root: &Path,
        check: std::sync::Arc<dyn a206_joshua::KeyCheck>,
    ) -> Result<Option<a206_core::JoshuaExposed>> {
        let Some(expose) = &config.expose else {
            return Ok(None);
        };
        expose.validate()?;
        let Some(ManagedProcess {
            kind: ManagedKind::Embedded(server),
            ..
        }) = self.processes.get_mut(&config.id)
        else {
            return Ok(None);
        };
        let addr = expose.address()?;
        let certificate = match &expose.tls {
            a206_core::JoshuaExposureTls::Off => None,
            a206_core::JoshuaExposureTls::Generated => {
                Some(crate::web::tls::Certificate::Generated)
            }
            a206_core::JoshuaExposureTls::Files { cert, key } => {
                Some(crate::web::tls::Certificate::Files {
                    cert: cert.trim().into(),
                    key: key.trim().into(),
                })
            }
        };
        let (tls, fingerprint) = match certificate {
            Some(certificate) => {
                let loaded = crate::web::tls::load(
                    root,
                    &expose.certificate_names()?,
                    &certificate,
                    std::time::SystemTime::now(),
                )
                .map_err(JoshuaError::ExposureTls)?;
                (
                    Some(axum_server::tls_rustls::RustlsConfig::from_config(
                        loaded.config,
                    )),
                    Some(loaded.fingerprint),
                )
            }
            None => (None, None),
        };
        let bound = server.expose(addr, tls, &expose.apis, check).await?;
        Ok(Some(a206_core::JoshuaExposed {
            url: expose.origin_on(bound.port())?,
            fingerprint,
        }))
    }

    /// Stop a gateway-owned Joshua instance. Returns `Ok(true)` if a managed instance was stopped.
    pub async fn stop_instance(&mut self, id: Id) -> Result<bool> {
        let Some(proc) = self.processes.remove(&id) else {
            return Ok(false);
        };
        if self.legacy_id == Some(id) {
            self.legacy_id = None;
        }
        match proc.kind {
            ManagedKind::Child { mut child, stdin } => {
                // For SSH instances, closing stdin triggers EOF in the remote supervisor
                // so it cleanly terminates its exact owned `joshua` PID before we tear down SSH.
                if let Some(stdin) = stdin {
                    drop(stdin);
                    if tokio::time::timeout(std::time::Duration::from_secs(3), child.wait())
                        .await
                        .is_ok()
                    {
                        return Ok(true);
                    }
                }
                child.kill().await.map_err(JoshuaError::Stop)?;
                child.wait().await.map_err(JoshuaError::Wait)?;
                Ok(true)
            }
            // An embedded server stops by cancelling its serve future and
            // awaiting the task; the port is released when that returns.
            #[cfg(unix)]
            ManagedKind::Embedded(server) => {
                server.stop().await;
                Ok(true)
            }
        }
    }

    /// Stop all gateway-owned Joshua processes (called during gateway shutdown).
    pub async fn stop_all(&mut self) {
        let ids: Vec<Id> = self.processes.keys().copied().collect();
        for id in ids {
            if let Err(err) = self.stop_instance(id).await {
                crate::error::handle("stop_joshua_on_shutdown", &err);
            }
        }
    }

    // ── Legacy single-model compatibility (used by existing StartJoshua/StopJoshua/JoshuaStatus) ─

    pub fn status(&mut self) -> Result<String> {
        let Some(id) = self.legacy_id else {
            return Ok("No managed Joshua process is running.".into());
        };
        let Some(proc) = self.processes.get_mut(&id) else {
            self.legacy_id = None;
            return Ok("No managed Joshua process is running.".into());
        };
        // Only single-model launches use the legacy paths; they are always
        // child processes, never embedded instances.
        let ManagedKind::Child { child, .. } = &mut proc.kind else {
            return Ok(format!(
                "{} is running (in this gateway process)",
                proc.label
            ));
        };
        if let Some(status) = child.try_wait().map_err(JoshuaError::Wait)? {
            self.processes.remove(&id);
            self.legacy_id = None;
            return Ok(format!("Managed process exited: {status}"));
        }
        Ok(format!(
            "{} is running (owned process {})",
            proc.label,
            child.id().unwrap_or_default()
        ))
    }

    pub async fn start(
        &mut self,
        label: String,
        model_file: String,
        port: u16,
        remote: Option<String>,
        root: &Path,
    ) -> Result<ProviderConfig> {
        self.status()?;
        if self.legacy_id.is_some() {
            return Err(JoshuaError::AlreadyRunning);
        }
        if label.trim().is_empty() || !valid_filename(&model_file) || port < MIN_JOSHUA_PORT {
            return Err(JoshuaError::InvalidRequest);
        }
        let probe = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .map_err(|source| JoshuaError::PortInUse { port, source })?;
        let mut command = if let Some(remote) = remote {
            let remote_cmd = format!(
                "unset JOSHUA_API_KEY; exec joshua serve --model \"$HOME/models/{model_file}\" --addr 127.0.0.1:{port}"
            );
            build_ssh_command(&remote, Some((port, port)), &remote_cmd)?
        } else {
            let models = models_directory()?;
            let model = models
                .join(&model_file)
                .canonicalize()
                .map_err(JoshuaError::MissingModel)?;
            let models = models
                .canonicalize()
                .map_err(JoshuaError::ModelsDirectory)?;
            if !model.starts_with(models) || !model.is_file() {
                return Err(JoshuaError::ModelEscapes);
            }
            let mut command = Command::new("joshua");
            command
                .arg("serve")
                .arg("--model")
                .arg(model)
                .arg("--addr")
                .arg(format!("127.0.0.1:{port}"))
                .env_remove("JOSHUA_API_KEY");
            command
        };
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("joshua.log"))
            .map_err(JoshuaError::Log)?;
        drop(probe);
        let child = command
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(JoshuaError::Log)?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .map_err(JoshuaError::Spawn)?;
        let id = Id::new_v4();
        self.next_generation = self.next_generation.wrapping_add(1);
        let generation = self.next_generation;
        self.processes.insert(
            id,
            ManagedProcess {
                kind: ManagedKind::Child { child, stdin: None },
                label: label.clone(),
                port,
                generation,
            },
        );
        self.legacy_id = Some(id);
        Ok(ProviderConfig {
            id: Id::new_v4(),
            label,
            base_url: format!("http://127.0.0.1:{port}/v1"),
            credential: None,
            api: Default::default(),
            shared: false,
        })
    }

    pub async fn stop(&mut self) -> Result<()> {
        if let Some(id) = self.legacy_id.take() {
            let _ = self.stop_instance(id).await?;
        }
        Ok(())
    }
}

/// Scan a local directory (up to 2 levels deep, matching Joshua's `--model-dir` discovery) for `.gguf` files.
pub fn scan_local_ggufs(root: &Path) -> Vec<JoshuaModelInfo> {
    let mut found = Vec::new();
    collect_ggufs(root, root, 0, &mut found);
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

fn collect_ggufs(root: &Path, current: &Path, depth: usize, out: &mut Vec<JoshuaModelInfo>) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "openface-torrents")
            {
                continue;
            }
            collect_ggufs(root, &path, depth + 1, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if a206_core::parse_gguf_split(&rel).is_some_and(|split| split.index > 1) {
                continue;
            }
            // Prefer the actual GGUF header over directory/filename heuristics
            // so a runnable model placed in a subfolder (e.g. `MTP/`) keeps its
            // local path and delete control.
            let is_companion = {
                #[cfg(unix)]
                match a206_joshua::is_runnable_gguf_header(&path) {
                    Some(true) => false,
                    Some(false) => true,
                    None => a206_core::is_local_companion_gguf_path(&rel),
                }
                #[cfg(not(unix))]
                {
                    a206_core::is_local_companion_gguf_path(&rel)
                }
            };
            if is_companion {
                continue;
            }
            let id = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| rel.clone());
            let size_bytes = std::fs::metadata(&path).ok().map(|m| m.len());
            let quantization = crate::hub::parse_quantization(&path);
            out.push(JoshuaModelInfo {
                id,
                path: Some(rel),
                size_bytes,
                quantization,
                loaded: false,
                n_ctx: None,
                max_context_length: None,
                backend: None,
                in_flight: None,
                max_concurrency: None,
            });
        }
    }
}

/// Whether a Joshua API error means authentication/vault failed rather than the server being offline.
pub fn is_auth_or_broker_error(err: &client::JoshuaApiError) -> bool {
    matches!(
        err,
        client::JoshuaApiError::Broker(_)
            | client::JoshuaApiError::HttpStatus {
                status: 401 | 403,
                ..
            }
    )
}

/// Probe a Joshua instance: merges local directory scan with live `/v1/models` and `/status`.
///
/// For embedded instances, probing dispatches directly in-process via `embedded`
/// (and reports `Stopped` without touching TCP if no handle is running).
/// Returns `Err(JoshuaError::Api(_))` when authentication or the vault broker failed so callers
/// never misinterpret a locked vault or bad token as a stopped server.
pub async fn probe_instance(
    config: &JoshuaInstanceConfig,
    managed_pid: Option<u32>,
    auth: Option<client::JoshuaBrokerAuth>,
    embedded: Option<EmbeddedHandle>,
) -> Result<(JoshuaRunState, Vec<JoshuaModelInfo>)> {
    let mut by_id: BTreeMap<String, JoshuaModelInfo> = BTreeMap::new();

    if matches!(config.host, JoshuaHost::Local)
        && let Ok(dir) = resolve_local_models_dir(&config.models_dir)
    {
        let local = match tokio::task::spawn_blocking(move || scan_local_ggufs(&dir)).await {
            Ok(models) => models,
            Err(error) => {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "local GGUF scan task failed"
                );
                Vec::new()
            }
        };
        for model in local {
            by_id.insert(model.id.clone(), model);
        }
    }

    let client = if config.embedded {
        #[cfg(unix)]
        {
            let Some(handle) = embedded else {
                return Ok((JoshuaRunState::Stopped, by_id.into_values().collect()));
            };
            JoshuaClient::embedded(handle)
        }
        #[cfg(not(unix))]
        {
            let _ = embedded;
            return Ok((JoshuaRunState::Stopped, by_id.into_values().collect()));
        }
    } else {
        let Ok(client) = JoshuaClient::with_auth(config.base_endpoint(), auth) else {
            return Ok((JoshuaRunState::Stopped, by_id.into_values().collect()));
        };
        client
    };

    let api_models = client.list_models().await;
    let status = client.status().await;

    match (api_models, status) {
        (Ok(models), status_res) => {
            for entry in models {
                let item = by_id
                    .entry(entry.id.clone())
                    .or_insert_with(|| JoshuaModelInfo {
                        id: entry.id.clone(),
                        path: None,
                        size_bytes: None,
                        quantization: crate::hub::parse_quantization(Path::new(&entry.id)),
                        loaded: false,
                        n_ctx: entry.context_length,
                        max_context_length: entry.max_context_length,
                        backend: None,
                        in_flight: None,
                        max_concurrency: None,
                    });
                if item.n_ctx.is_none() {
                    item.n_ctx = entry.context_length;
                }
                if entry.max_context_length.is_some() {
                    item.max_context_length = entry.max_context_length;
                }
            }
            let version = if let Ok(st) = status_res {
                for loaded in st.models {
                    let item = by_id
                        .entry(loaded.id.clone())
                        .or_insert_with(|| JoshuaModelInfo {
                            id: loaded.id.clone(),
                            path: None,
                            size_bytes: None,
                            quantization: crate::hub::parse_quantization(Path::new(&loaded.id)),
                            loaded: true,
                            n_ctx: loaded.n_ctx,
                            max_context_length: None,
                            backend: loaded.backend.clone(),
                            in_flight: loaded.in_flight,
                            max_concurrency: loaded.max_concurrency,
                        });
                    item.loaded = true;
                    if loaded.n_ctx.is_some() {
                        item.n_ctx = loaded.n_ctx;
                    }
                    item.backend = loaded.backend;
                    item.in_flight = loaded.in_flight;
                    item.max_concurrency = loaded.max_concurrency;
                }
                st.version
            } else {
                None
            };
            Ok((
                JoshuaRunState::Running {
                    managed: managed_pid.is_some(),
                    pid: managed_pid,
                    version,
                },
                by_id.into_values().collect(),
            ))
        }
        (Err(err), _) if is_auth_or_broker_error(&err) => Err(JoshuaError::Api(err)),
        (Err(_), _) => {
            let state = if managed_pid.is_some() {
                JoshuaRunState::Starting
            } else {
                JoshuaRunState::Stopped
            };
            Ok((state, by_id.into_values().collect()))
        }
    }
}

/// Detect whether `joshua` is installed on `host` and read its version and path.
/// `build` is the instance's installed build, if it has its own root.
pub async fn detect_binary(
    host: &JoshuaHost,
    build: Option<&[JoshuaBackend]>,
) -> Result<BinaryDetection> {
    match host {
        JoshuaHost::Local => {
            let bin = resolve_local_joshua_binary(build);
            let mut version = Command::new(&bin);
            version.arg("--version");
            local_env(&mut version, build);
            let version_out = version.output().await;
            let Ok(out) = version_out else {
                return Ok(BinaryDetection::default());
            };
            if !out.status.success() {
                return Ok(BinaryDetection::default());
            }
            let version = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let binary_path = if bin.is_file() {
                Some(bin.to_string_lossy().into_owned())
            } else {
                find_in_path("joshua")
            };
            Ok(BinaryDetection {
                installed_version: version,
                binary_path,
            })
        }
        JoshuaHost::Ssh { endpoint, .. } => {
            let remote_cmd = format!(
                "sh -c '{}command -v joshua && joshua --version'",
                remote_env(build)
            );
            let out = build_ssh_command(endpoint, None, &remote_cmd)?
                .output()
                .await
                .map_err(JoshuaError::CommandIo)?;
            if !out.status.success() {
                return Ok(BinaryDetection::default());
            }
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines().map(str::trim).filter(|s| !s.is_empty());
            let binary_path = lines.next().map(ToOwned::to_owned);
            let installed_version = lines.next().map(ToOwned::to_owned);
            Ok(BinaryDetection {
                installed_version,
                binary_path,
            })
        }
    }
}

/// The commit Cargo recorded for the `joshua` it installed into the root
/// holding `binary_path` (`<root>/bin/joshua`, `<root>/.crates2.json`).
/// `None` when the file is missing, unreadable or names no git commit.
pub async fn detect_installed_commit(host: &JoshuaHost, binary_path: &str) -> Option<String> {
    let root = Path::new(binary_path).parent()?.parent()?;
    let manifest = root.join(".crates2.json");
    let text = match host {
        JoshuaHost::Local => tokio::fs::read_to_string(&manifest).await.ok()?,
        JoshuaHost::Ssh { endpoint, .. } => {
            let manifest = manifest.to_str()?;
            // A path from the host itself, quoted only if it is plain.
            if !manifest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
            {
                return None;
            }
            let out = build_ssh_command(endpoint, None, &format!("cat \"{manifest}\""))
                .ok()?
                .kill_on_drop(true)
                .output();
            let out = tokio::time::timeout(PROBE_TIMEOUT, out).await.ok()?.ok()?;
            if !out.status.success() {
                return None;
            }
            String::from_utf8(out.stdout).ok()?
        }
    };
    installed_commit(&text)
}

/// The git commit of the `joshua` package in a Cargo `.crates2.json`: its
/// install key reads `joshua <version> (git+<url>#<commit>)`.
fn installed_commit(manifest: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(manifest).ok()?;
    value.get("installs")?.as_object()?.keys().find_map(|key| {
        let rest = key.strip_prefix("joshua ")?;
        let (_, commit) = rest.split_once("#")?;
        let commit = commit.trim_end_matches(')');
        is_commit(commit).then(|| commit.to_ascii_lowercase())
    })
}

fn is_commit(text: &str) -> bool {
    (7..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// How long a newest-commit lookup, found or not, is reused.
const LATEST_COMMIT_TTL: std::time::Duration = std::time::Duration::from_secs(600);
/// How long `git ls-remote` may take.
const LATEST_COMMIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The newest commit of joshua's repository (`git ls-remote <repo> HEAD`),
/// reused for [`LATEST_COMMIT_TTL`], a failed lookup too, so a host without
/// git or network does not wait on every refresh. `None` when git is
/// missing, the network is unreachable or the answer is not a commit.
pub async fn latest_commit() -> Option<String> {
    if let Ok(cached) = latest_commit_cache().lock()
        && let Some((at, commit)) = cached.as_ref()
        && at.elapsed() < LATEST_COMMIT_TTL
    {
        return commit.clone();
    }
    let commit = ls_remote_head().await;
    if let Ok(mut cached) = latest_commit_cache().lock() {
        *cached = Some((std::time::Instant::now(), commit.clone()));
    }
    commit
}

/// Record a commit just built from joshua's repository as its newest, so a
/// refresh right after an install does not compare it with an older cached
/// answer and recommend reinstalling again.
pub fn note_latest_commit(commit: &str) {
    if let Ok(mut cached) = latest_commit_cache().lock() {
        *cached = Some((std::time::Instant::now(), Some(commit.to_ascii_lowercase())));
    }
}

type LatestCommit = Option<(std::time::Instant, Option<String>)>;

fn latest_commit_cache() -> &'static std::sync::Mutex<LatestCommit> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<LatestCommit>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

async fn ls_remote_head() -> Option<String> {
    let out = Command::new("git")
        .args(["ls-remote", JOSHUA_REPO_URL, "HEAD"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(LATEST_COMMIT_TIMEOUT, out)
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .filter(|c| is_commit(c))?
            .to_ascii_lowercase(),
    )
}

fn find_in_path(binary: &str) -> Option<String> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// Maximum number of split shards formatted into a single remote SSH `rm`
/// command to keep command lines bounded.
const MAX_REMOTE_SPLIT_DELETE_SHARDS: u16 = 64;

/// When `file_name` is part 1 of a numbered split GGUF (`*-00001-of-0000N.gguf`),
/// return the exact sibling shard filenames (`2..=N`) preserving prefix, `-of-`
/// casing, digit widths, and `.gguf` extension casing. Returns an empty vector
/// when `total` exceeds `max_shards`.
fn split_sibling_filenames(file_name: &str, max_shards: u16) -> Vec<String> {
    let Some(split) = a206_core::parse_gguf_split(file_name) else {
        return Vec::new();
    };
    if split.index != 1 || split.total > max_shards {
        return Vec::new();
    }
    let Some(dot_pos) = file_name.rfind('.') else {
        return Vec::new();
    };
    let stem = &file_name[..dot_pos];
    let ext = &file_name[dot_pos..];
    let lower_stem = stem.to_ascii_lowercase();
    let Some(of_pos) = lower_stem.rfind("-of-") else {
        return Vec::new();
    };
    let of_sep = &stem[of_pos..of_pos + 4];
    let total_str = &stem[of_pos + 4..];
    let before_of = &stem[..of_pos];
    let Some(dash_pos) = before_of.rfind('-') else {
        return Vec::new();
    };
    let prefix = &before_of[..=dash_pos];
    let index_width = before_of[dash_pos + 1..].len();
    (2..=split.total)
        .map(|idx| format!("{prefix}{idx:0index_width$}{of_sep}{total_str}{ext}"))
        .filter(|name| crate::hub::valid_file_path(name))
        .collect()
}

/// Build a remote SSH deletion command that verifies physical parent containment
/// (`cd -P` / `pwd -P`) and unlinks the named entry (plus any sibling split
/// shards when deleting part 1) without following a final symlink.
fn build_remote_delete_command(remote_dir: &str, relative_path: &str) -> String {
    let (parent_rel, file_name) = match relative_path.rsplit_once('/') {
        Some((p, f)) => (Some(p), f),
        None => (None, relative_path),
    };
    let parent_expr = match parent_rel {
        Some(p) => format!("{remote_dir}/{p}"),
        None => remote_dir.to_owned(),
    };
    let mut targets = Vec::new();
    for sibling in split_sibling_filenames(file_name, MAX_REMOTE_SPLIT_DELETE_SHARDS) {
        targets.push(format!("\"$parent/{sibling}\""));
    }
    // Remove part 1 last so an interrupted delete keeps the primary entry visible for retry.
    targets.push(format!("\"$parent/{file_name}\""));
    let targets = targets.join(" ");
    format!(
        "root=$(cd -P -- \"{remote_dir}\" && pwd -P) && \
         parent=$(cd -P -- \"{parent_expr}\" && pwd -P) && \
         case \"$parent\" in \"$root\"|\"$root\"/*) ;; *) exit 1 ;; esac && \
         rm -f -- {targets}"
    )
}

/// Delete a GGUF file strictly inside `models_dir` (local or SSH).
///
/// When `relative_path` is part 1 of a numbered split GGUF, also removes its
/// exact sibling shards (`2..=N`) in the same directory before unlinking part 1,
/// so deleting the logical model entry never strands hidden trailing shards and
/// a failed sibling unlink leaves part 1 in place for retry.
///
/// Never follows a final symlink (removing an alias leaves its target intact) and
/// rejects parent directory symlinks that escape `models_dir`.
pub async fn delete_model_file(
    host: &JoshuaHost,
    models_dir: &str,
    relative_path: &str,
) -> Result<()> {
    validate_models_dir(models_dir)?;
    if !crate::hub::valid_file_path(relative_path)
        || !relative_path.to_ascii_lowercase().ends_with(".gguf")
    {
        return Err(JoshuaError::ModelEscapes);
    }
    match host {
        JoshuaHost::Local => {
            let root = resolve_local_models_dir(models_dir)?;
            // `cap_std::fs::Dir` enforces directory-scoped path resolution (blocking
            // parent symlink escapes) and `remove_file` unlinks the entry itself
            // without following a final symlink.
            let dir = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority())
                .map_err(JoshuaError::ModelsDirectory)?;
            let meta = dir.symlink_metadata(relative_path).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    JoshuaError::MissingModel(err)
                } else {
                    JoshuaError::ModelEscapes
                }
            })?;
            if meta.is_dir() {
                return Err(JoshuaError::ModelEscapes);
            }

            // Derive exact sibling shard paths (preserving padding and suffix
            // casing), intersect with exact on-disk directory entry names (so
            // case-insensitive volumes never match another model's prefix), and
            // validate every existing sibling before unlinking.
            let (parent_rel, file_name) = match relative_path.rsplit_once('/') {
                Some((p, f)) => (Some(p), f),
                None => (None, relative_path),
            };
            let derived_siblings = split_sibling_filenames(file_name, u16::MAX);
            let mut existing_siblings = Vec::new();
            if !derived_siblings.is_empty() {
                let entries = match parent_rel {
                    Some(p) => dir.read_dir(p),
                    None => dir.read_dir("."),
                }
                .map_err(JoshuaError::ModelsDirectory)?;
                let mut actual_entries = std::collections::HashSet::new();
                for entry in entries {
                    let entry = entry.map_err(JoshuaError::ModelsDirectory)?;
                    if let Some(name) = entry.file_name().to_str() {
                        actual_entries.insert(name.to_owned());
                    }
                }
                for sibling_name in derived_siblings {
                    if !actual_entries.contains(&sibling_name) {
                        continue;
                    }
                    let sibling_rel = match parent_rel {
                        Some(p) => format!("{p}/{sibling_name}"),
                        None => sibling_name,
                    };
                    match dir.symlink_metadata(&sibling_rel) {
                        Ok(sib_meta) if sib_meta.is_dir() => {
                            return Err(JoshuaError::ModelEscapes);
                        }
                        Ok(_) => existing_siblings.push(sibling_rel),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(_) => return Err(JoshuaError::ModelEscapes),
                    }
                }
            }

            // Unlink trailing shards before part 1 so that if any sibling unlink
            // fails, part 1 remains present and the user can retry deletion.
            for sibling_rel in existing_siblings {
                if let Err(err) = dir.remove_file(&sibling_rel)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(JoshuaError::MissingModel(err));
                }
            }
            dir.remove_file(relative_path)
                .map_err(JoshuaError::MissingModel)?;
            Ok(())
        }
        JoshuaHost::Ssh { endpoint, .. } => {
            let remote_dir = remote_models_dir_expr(models_dir);
            let remote_cmd = build_remote_delete_command(&remote_dir, relative_path);
            let out = build_ssh_command(endpoint, None, &remote_cmd)?
                .output()
                .await
                .map_err(JoshuaError::CommandIo)?;
            if !out.status.success() {
                return Err(JoshuaError::DeployFailed {
                    status: out.status.code().unwrap_or(-1),
                });
            }
            Ok(())
        }
    }
}

/// A fixed POSIX shell probe (no interpolated input) that prints one token
/// per finding; [`parse_backend_probe`] reads them. The CUDA toolkit is often
/// installed outside `PATH`, so its usual directory is checked too.
const BACKEND_PROBE: &str = "\
    PATH=\"$PATH:/usr/local/cuda/bin:/opt/cuda/bin\"; \
    [ \"$(uname -s)\" = Darwin ] && echo metal; \
    command -v nvidia-smi >/dev/null 2>&1 && nvidia-smi -L >/dev/null 2>&1 && echo nvidia_gpu; \
    command -v nvcc >/dev/null 2>&1 && echo nvcc; \
    if command -v ldconfig >/dev/null 2>&1; then libs=$(ldconfig -p 2>/dev/null); \
      case \"$libs\" in *libOpenCL.so*) echo opencl;; esac; \
      case \"$libs\" in *libvulkan.so*) echo vulkan;; esac; fi; \
    command -v sycl-ls >/dev/null 2>&1 && command -v icpx >/dev/null 2>&1 && echo sycl; \
    exit 0";

/// How long the GPU probe may take, including an SSH connection.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Read [`BACKEND_PROBE`]'s output. Unknown tokens are ignored.
fn parse_backend_probe(output: &str) -> JoshuaHostBackends {
    let found: std::collections::BTreeSet<&str> = output.split_whitespace().collect();
    let mut backends = JoshuaHostBackends::default();
    if found.contains("nvidia_gpu") {
        if found.contains("nvcc") {
            backends.ready.push(JoshuaBackend::Cuda);
        } else {
            backends.missing_toolkit.push(JoshuaBackend::Cuda);
        }
    }
    for (token, backend) in [
        ("metal", JoshuaBackend::Metal),
        ("opencl", JoshuaBackend::Opencl),
        ("vulkan", JoshuaBackend::Vulkan),
        ("sycl", JoshuaBackend::Sycl),
    ] {
        if found.contains(token) {
            backends.ready.push(backend);
        }
    }
    backends
}

/// Probe `host` for the GPU backends `joshua` could be built with there.
pub async fn detect_backends(host: &JoshuaHost) -> Result<JoshuaHostBackends> {
    let mut command = match host {
        JoshuaHost::Local => {
            let mut c = Command::new("sh");
            c.args(["-c", BACKEND_PROBE]);
            c
        }
        // The login shell may not be POSIX (fish); the probe runs in `sh`.
        JoshuaHost::Ssh { endpoint, .. } => {
            build_ssh_command(endpoint, None, &format!("sh -c '{BACKEND_PROBE}'"))?
        }
    };
    command.stdin(Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .map_err(|_| JoshuaError::ProbeTimeout)?
        .map_err(JoshuaError::CommandIo)?;
    if !out.status.success() {
        return Err(JoshuaError::DeployFailed {
            status: out.status.code().unwrap_or(-1),
        });
    }
    Ok(parse_backend_probe(&String::from_utf8_lossy(&out.stdout)))
}

/// joshua cargo features every install builds besides its default `pull`:
/// they need no GPU toolkit, so an external joshua offers every serve option
/// the embedded engine does (HTTPS and distributed placement).
const TOOLCHAIN_FEATURES: [&str; 2] = ["distributed", "tls"];

/// The `cargo install` arguments for `joshua` with `backends` and
/// [`TOOLCHAIN_FEATURES`] enabled; the caller adds `--root` for the host.
fn install_args(update: bool, backends: &[JoshuaBackend]) -> Vec<String> {
    let mut args: Vec<String> = ["install", "--git", JOSHUA_REPO_URL, "joshua"]
        .map(str::to_owned)
        .into();
    let mut features: Vec<&str> = backends.iter().map(|b| b.feature()).collect();
    features.extend(TOOLCHAIN_FEATURES);
    features.sort_unstable();
    features.dedup();
    args.push("--features".to_owned());
    args.push(features.join(","));
    if update {
        args.push("--force".to_owned());
    }
    args
}

/// Install or update `joshua` on `host` via `cargo install`, with the Cargo
/// features of `backends`, under that build's own root, streaming output
/// lines. The installed executable must then run, or the install fails.
pub async fn install_or_update<F>(
    host: &JoshuaHost,
    update: bool,
    backends: &[JoshuaBackend],
    mut on_line: F,
) -> Result<BinaryDetection>
where
    F: FnMut(String),
{
    let args = install_args(update, backends);
    // A CUDA build needs `nvcc`, which often lives outside `PATH`.
    let cuda = backends.contains(&JoshuaBackend::Cuda);
    let root = build_root(backends);
    let mut cmd = match host {
        JoshuaHost::Local => {
            let home = PathBuf::from(std::env::var_os("HOME").ok_or(JoshuaError::NoHome)?);
            let mut c = Command::new("cargo");
            c.args(&args)
                .arg("--root")
                .arg(home.join(&root))
                .env("PATH", local_install_path(&home, cuda));
            c
        }
        JoshuaHost::Ssh { endpoint, .. } => {
            // Every argument is a fixed word or a feature name from
            // `JoshuaBackend::feature`, so none needs quoting; the script
            // runs in `sh` whatever the login shell.
            let cuda_path = if cuda {
                format!(":{CUDA_BIN}")
            } else {
                String::new()
            };
            let remote_cmd = format!(
                "sh -c 'export PATH=\"$HOME/.cargo/bin:$PATH{cuda_path}\"; \
                 cargo {} --root \"$HOME/{root}\" 2>&1'",
                args.join(" ")
            );
            build_ssh_command(endpoint, None, &remote_cmd)?
        }
    };

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(JoshuaError::Spawn)?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(64);

    if let Some(out) = stdout {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    if let Some(err) = stderr {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);

    while let Some(line) = rx.recv().await {
        on_line(line);
    }

    let status = child.wait().await.map_err(JoshuaError::Wait)?;
    if !status.success() {
        return Err(JoshuaError::DeployFailed {
            status: status.code().unwrap_or(-1),
        });
    }
    verify_build(host, backends).await
}

/// The most of a failed version check's output kept for the error.
const MAX_DIAGNOSTIC: usize = 600;

/// Run the freshly installed build's `--version` the way it will be launched,
/// failing with the exit status and the tail of its output when it does not
/// run (a missing shared library, say), unlike the tolerant [`detect_binary`].
async fn verify_build(host: &JoshuaHost, backends: &[JoshuaBackend]) -> Result<BinaryDetection> {
    let binary = resolve_local_joshua_binary(Some(backends));
    let mut command = match host {
        JoshuaHost::Local => {
            let mut c = Command::new(&binary);
            c.arg("--version");
            local_env(&mut c, Some(backends));
            c
        }
        JoshuaHost::Ssh { endpoint, .. } => {
            build_ssh_command(endpoint, None, &remote_verify_command(backends))?
        }
    };
    let out = command
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(JoshuaError::CommandIo)?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let ran_and_failed = match host {
        // A local check that ran at all reached the executable.
        JoshuaHost::Local => !out.status.success(),
        // Only the script's own code says the build ran and failed (it has
        // already removed it); any other failure, such as ssh's 255 for a
        // lost connection, proves nothing about the build.
        JoshuaHost::Ssh { .. } => out.status.code() == Some(REMOTE_BUILD_FAILED),
    };
    let output = || {
        let mut text = stdout.clone().into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        text
    };
    if !out.status.success() && !ran_and_failed {
        return Err(JoshuaError::VerifyInconclusive {
            status: out.status.code(),
            detail: diagnostic_tail(&output()),
        });
    }
    if ran_and_failed {
        // A build that does not run must not stay where launches find it.
        if matches!(host, JoshuaHost::Local)
            && let Err(err) = std::fs::remove_file(&binary)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                error = &err as &dyn std::error::Error,
                "could not remove a joshua build that failed its check"
            );
        }
        let (status, text) = match host {
            JoshuaHost::Local => (out.status.code(), output()),
            JoshuaHost::Ssh { .. } => split_remote_status(&output()),
        };
        return Err(JoshuaError::InstalledUnusable {
            build: build_key(backends),
            status,
            detail: diagnostic_tail(&text),
        });
    }
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    Ok(match host {
        JoshuaHost::Local => BinaryDetection {
            installed_version: lines.next().map(ToOwned::to_owned),
            binary_path: Some(binary.to_string_lossy().into_owned()),
        },
        JoshuaHost::Ssh { .. } => BinaryDetection {
            binary_path: lines.next().map(ToOwned::to_owned),
            installed_version: lines.next().map(ToOwned::to_owned),
        },
    })
}

/// The last [`MAX_DIAGNOSTIC`] bytes of `text`, trimmed, on a char boundary.
fn diagnostic_tail(text: &str) -> String {
    let text = text.trim();
    let start = text
        .char_indices()
        .map(|(at, _)| at)
        .find(|at| text.len() - at <= MAX_DIAGNOSTIC)
        .unwrap_or(text.len());
    text[start..].to_owned()
}

/// The line [`remote_verify_command`] prints with the build's own exit code.
const REMOTE_STATUS_PREFIX: &str = "a206-joshua-status=";

/// Take the build's exit code line out of the remote check's output.
fn split_remote_status(text: &str) -> (Option<i32>, String) {
    let mut status = None;
    let rest: Vec<&str> = text
        .lines()
        .filter(
            |line| match line.trim().strip_prefix(REMOTE_STATUS_PREFIX) {
                Some(code) => {
                    status = code.trim().parse().ok();
                    false
                }
                None => true,
            },
        )
        .collect();
    (status, rest.join("\n"))
}

/// The exit code [`remote_verify_command`] uses for "the build ran and
/// failed"; ssh itself exits 255 and a missing shell 126/127.
const REMOTE_BUILD_FAILED: i32 = 3;

/// One remote script that runs the build's exact executable and, only when it
/// ran and failed, removes it in the same session, so a dropped connection
/// can never be mistaken for a broken build.
fn remote_verify_command(backends: &[JoshuaBackend]) -> String {
    let env = remote_env(Some(backends));
    let root = build_root(backends);
    format!(
        "sh -c '{env}b=\"$HOME/{root}/bin/joshua\"; \
         if out=$(\"$b\" --version 2>&1); then echo \"$b\"; echo \"$out\"; \
         else st=$?; rm -f \"$b\"; echo \"$out\"; echo \"{REMOTE_STATUS_PREFIX}$st\"; exit {REMOTE_BUILD_FAILED}; fi'"
    )
}

/// Build a symlink-safe remote SSH upload command using `mktemp` (`O_CREAT|O_EXCL`)
/// and non-clobbering atomic rename into `models_dir/folder`. With
/// `existing_ok`, a regular file already at the destination counts as done.
/// Publication waits for exactly `size` bytes: if the SSH client dies, the
/// remote `cat` sees end of input early and the short file is discarded.
fn build_remote_upload_command(
    remote_dir: &str,
    folder: &str,
    file_name: &str,
    existing_ok: bool,
    size: u64,
) -> String {
    let keep = if existing_ok {
        "{ [ -f \"$dest\" ] && [ ! -L \"$dest\" ] && cat >/dev/null && exit 0; true; } && "
    } else {
        ""
    };
    format!(
        "mkdir -p \"{remote_dir}\" && [ ! -L \"{remote_dir}\" ] && \
         {{ [ -d \"{remote_dir}/{folder}\" ] || mkdir \"{remote_dir}/{folder}\"; }} && \
         [ ! -L \"{remote_dir}/{folder}\" ] && [ -d \"{remote_dir}/{folder}\" ] && \
         dest=\"{remote_dir}/{folder}/{file_name}\" && \
         {keep}[ ! -e \"$dest\" ] && [ ! -L \"$dest\" ] && \
         tmp=$(mktemp \"{remote_dir}/{folder}/.a206-upload.XXXXXX\") && \
         trap 'rm -f -- \"$tmp\"' EXIT && \
         cat > \"$tmp\" && \
         [ \"$(wc -c < \"$tmp\" | tr -d ' ')\" = {size} ] && \
         mv -n -- \"$tmp\" \"$dest\" && \
         [ -f \"$dest\" ] && [ ! -L \"$dest\" ] && \
         trap - EXIT"
    )
}

/// The name a downloaded model's tokenizer takes beside its GGUF.
pub const TOKENIZER_FILE: &str = "tokenizer.json";

/// Upload a verified local file (a GGUF or its [`TOKENIZER_FILE`]) into
/// `folder` under a remote SSH instance's `models_dir` atomically, without
/// following symlinks at the staging or destination paths.
pub async fn upload_verified_file_to_ssh(
    endpoint: &str,
    models_dir: &str,
    folder: &str,
    file_name: &str,
    local_file: &Path,
) -> Result<()> {
    validate_models_dir(models_dir)?;
    let tokenizer = file_name == TOKENIZER_FILE;
    if !valid_filename(folder)
        || !valid_filename(file_name)
        || !(tokenizer || file_name.to_ascii_lowercase().ends_with(".gguf"))
    {
        return Err(JoshuaError::ModelEscapes);
    }
    let remote_dir = remote_models_dir_expr(models_dir);
    let file = std::fs::File::open(local_file).map_err(JoshuaError::MissingModel)?;
    let size = file.metadata().map_err(JoshuaError::MissingModel)?.len();
    let remote_cmd = build_remote_upload_command(&remote_dir, folder, file_name, tokenizer, size);
    // A cancelled download drops this future; the SSH client must die with it.
    let out = build_ssh_command(endpoint, None, &remote_cmd)?
        .kill_on_drop(true)
        .stdin(Stdio::from(file))
        .output()
        .await
        .map_err(JoshuaError::CommandIo)?;
    if !out.status.success() {
        return Err(JoshuaError::DeployFailed {
            status: out.status.code().unwrap_or(-1),
        });
    }
    Ok(())
}

/// Inspect an existing file in `folder` under a remote SSH instance's
/// `models_dir`. Returns `Ok(None)` if absent, `Err(JoshuaError::ModelEscapes)`
/// if it is a symlink or non-regular file, or `Ok(Some(sha256_hex))` if present.
pub async fn remote_file_sha256(
    endpoint: &str,
    models_dir: &str,
    folder: &str,
    file_name: &str,
) -> Result<Option<String>> {
    validate_models_dir(models_dir)?;
    let tokenizer = file_name == TOKENIZER_FILE;
    if !valid_filename(folder)
        || !valid_filename(file_name)
        || !(tokenizer || file_name.to_ascii_lowercase().ends_with(".gguf"))
    {
        return Err(JoshuaError::ModelEscapes);
    }
    let remote_dir = remote_models_dir_expr(models_dir);
    let remote_cmd = format!(
        "dest=\"{remote_dir}/{folder}/{file_name}\"; \
         if [ ! -e \"$dest\" ] && [ ! -L \"$dest\" ]; then echo MISSING; exit 0; fi; \
         if [ -L \"$dest\" ] || [ ! -f \"$dest\" ]; then echo UNSAFE; exit 0; fi; \
         if command -v sha256sum >/dev/null 2>&1; then sha256sum -- \"$dest\" | awk '{{print $1}}'; \
         elif command -v shasum >/dev/null 2>&1; then shasum -a 256 -- \"$dest\" | awk '{{print $1}}'; \
         else echo UNSUPPORTED; fi"
    );
    let out = build_ssh_command(endpoint, None, &remote_cmd)?
        .kill_on_drop(true)
        .output()
        .await
        .map_err(JoshuaError::CommandIo)?;
    if !out.status.success() {
        return Err(JoshuaError::DeployFailed {
            status: out.status.code().unwrap_or(-1),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if text == "MISSING" {
        Ok(None)
    } else if text == "UNSAFE" {
        Err(JoshuaError::ModelEscapes)
    } else if crate::hub::is_sha256_hex(&text) {
        Ok(Some(text.to_ascii_lowercase()))
    } else {
        // Remote host could not hash the file; treat as non-matching existing file.
        Ok(Some(String::new()))
    }
}

/// The longest model folder name; filesystems allow 255 bytes.
const MAX_MODEL_FOLDER: usize = 128;

/// The folder a GGUF at `gguf_path` in Hub repository `repo_id` goes in
/// under `models_dir`: `namespace--name`, plus `--dir--sub` for a GGUF in a
/// subdirectory, since each directory may ship its own tokenizer. Every model
/// keeps its own tokenizer beside it, and two namespaces' same-named repos
/// never share one (the Hub forbids `--` and `..` inside either part of a
/// repo id). A directory path that would be ambiguous (a segment containing
/// `--`), unsafe as a name, or too long becomes `namespace--name--` plus a
/// hash of the repo and directory instead.
pub fn hub_model_folder(repo_id: &str, gguf_path: &str) -> Option<String> {
    use sha2::Digest as _;
    let repo = repo_id.trim().trim_matches('/');
    if !crate::hub::valid_repo_id(repo) {
        return None;
    }
    let (namespace, name) = repo.split_once('/')?;
    if [namespace, name]
        .iter()
        .any(|part| part.contains("--") || part.contains("..") || part.starts_with('.'))
    {
        return None;
    }
    let base = format!("{namespace}--{name}");
    let dir = gguf_path
        .trim_matches('/')
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .filter(|dir| !dir.is_empty());
    let readable = match dir {
        None => base.clone(),
        Some(dir) => format!("{base}--{}", dir.replace('/', "--")),
    };
    let unambiguous = dir.is_none_or(|dir| {
        dir.split('/')
            .all(|seg| !seg.is_empty() && !seg.contains("--"))
    });
    if unambiguous && readable.len() <= MAX_MODEL_FOLDER && valid_filename(&readable) {
        return Some(readable);
    }
    let digest = format!(
        "{:x}",
        sha2::Sha256::digest(format!("{repo}/{}", dir.unwrap_or("")))
    );
    // `base` is ASCII (checked by `valid_repo_id`), so any byte is a boundary.
    let kept = base.len().min(MAX_MODEL_FOLDER - 18);
    let folder = format!("{}--{}", &base[..kept], &digest[..16]);
    valid_filename(&folder).then_some(folder)
}

/// The names a generated certificate for an exposure covers: its address,
/// or `localhost` and the loopback addresses when it listens on all of them.
#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{
        DEFAULT_JOSHUA_EXPERT_PLACEMENT, DEFAULT_JOSHUA_N_CTX, DEFAULT_JOSHUA_PREFILL_CHUNK,
        JoshuaFlag,
    };
    use uuid::Uuid;

    #[test]
    fn model_argument_cannot_escape_or_inject() {
        for name in ["../x", "-x", "x;echo", "x$(id)", "x\ny", "x/y"] {
            assert!(!valid_filename(name));
        }
    }

    #[test]
    fn models_dir_validation_rejects_traversal_and_shell_metacharacters() {
        assert!(validate_models_dir("~/models").is_ok());
        assert!(validate_models_dir("/var/lib/joshua/models").is_ok());
        for bad in [
            "",
            "-bad",
            "~/models/../etc",
            "~/models;rm -rf /",
            "~/models$(id)",
            "~/models with spaces",
            "/tmp/~bad",
        ] {
            assert!(
                validate_models_dir(bad).is_err(),
                "expected invalid models_dir: {bad}"
            );
        }
    }

    #[test]
    fn instance_config_validation_checks_ports_device_and_workers() {
        let mut cfg = JoshuaInstanceConfig {
            id: Id::new_v4(),
            name: format!("inst-{}", Uuid::new_v4().simple()),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: 8331,
            models_dir: "~/models".into(),
            options: JoshuaServeOptions {
                device: Some("cuda".into()),
                n_ctx: Some(8192),
                expert_placement: Some("host".into()),
                tool_call_parser: Some("hermes".into()),
                workers: vec!["10.0.0.2:9000".into()],
                flags: Some(vec![JoshuaFlag {
                    name: "chat-template".into(),
                    values: vec!["{{ messages }}\n".into()],
                }]),
            },
            credential: None,
            auto_register_provider: true,
            build_backends: None,
            expose: None,
        };
        assert!(validate_instance_config(&cfg).is_ok());

        cfg.local_port = 1024;
        assert!(validate_instance_config(&cfg).is_err());
        cfg.local_port = 8331;

        cfg.options.device = Some("badgpu".into());
        assert!(validate_instance_config(&cfg).is_err());
        cfg.options.device = Some("auto".into());

        cfg.options.expert_placement = Some("sideways".into());
        assert!(matches!(
            validate_instance_config(&cfg),
            Err(JoshuaError::InvalidExpertPlacement { .. })
        ));
        for placement in ["auto", "device", "gpu", "vram", "host", "cpu", "ram", ""] {
            cfg.options.expert_placement = Some(placement.into());
            assert!(
                validate_instance_config(&cfg).is_ok(),
                "expected valid expert placement: {placement}"
            );
        }
        cfg.options.expert_placement = None;

        cfg.options.workers = vec!["bad;worker".into()];
        assert!(validate_instance_config(&cfg).is_err());
        cfg.options.workers.clear();

        // Other serve flags: a plain long name, never one Agent 206 sets
        // itself, and no NUL in a value.
        let flag = |name: &str, value: &str| JoshuaFlag {
            name: name.into(),
            values: vec![value.into()],
        };
        for (bad, want_managed) in [
            ("--temp", false),
            ("Temp", false),
            ("te mp", false),
            ("", false),
            ("addr", true),
            ("api-key", true),
            ("model-dir", true),
            ("n-ctx", true),
            ("tls-cert", true),
        ] {
            cfg.options.flags = Some(vec![flag(bad, "1")]);
            let err = validate_instance_config(&cfg).unwrap_err();
            if want_managed {
                assert!(
                    matches!(err, JoshuaError::ManagedFlag { .. }),
                    "{bad}: {err:?}"
                );
            } else {
                assert!(
                    matches!(err, JoshuaError::InvalidFlag { .. }),
                    "{bad}: {err:?}"
                );
            }
        }
        cfg.options.flags = Some(vec![flag("temp", "0\u{0}")]);
        assert!(matches!(
            validate_instance_config(&cfg),
            Err(JoshuaError::FlagValue { .. })
        ));
        // Locally any other text is passed as one argument; over SSH, text the
        // remote shell would interpret is refused.
        cfg.options.flags = Some(vec![flag("chat-template", "{{ \"$x\" }}\n")]);
        assert!(validate_instance_config(&cfg).is_ok());
        cfg.host = JoshuaHost::Ssh {
            endpoint: "ssh://user@gpu-box".into(),
            remote_port: 8331,
        };
        assert!(matches!(
            validate_instance_config(&cfg),
            Err(JoshuaError::RemoteFlagValue { .. })
        ));
        cfg.options.flags = Some(vec![
            flag("temp", "-0.5"),
            flag("cors-origin", "https://a.example"),
        ]);
        assert!(validate_instance_config(&cfg).is_ok());
    }

    #[test]
    fn build_serve_args_uses_model_dir_and_options() {
        let args = build_serve_args(
            "/srv/models",
            8331,
            &JoshuaServeOptions {
                device: Some("metal".into()),
                n_ctx: Some(16384),
                expert_placement: Some("device".into()),
                tool_call_parser: None,
                workers: vec!["10.0.0.5:9001".into()],
                flags: Some(vec![
                    JoshuaFlag {
                        name: "mmap".into(),
                        values: Vec::new(),
                    },
                    JoshuaFlag {
                        name: "presence-penalty".into(),
                        values: vec!["-0.5".into()],
                    },
                    JoshuaFlag {
                        name: "lora-scaled".into(),
                        values: vec!["a.gguf".into(), "0.5".into()],
                    },
                ]),
            },
        );
        assert_eq!(
            args,
            vec![
                "serve",
                "--model-dir",
                "/srv/models",
                "--addr",
                "127.0.0.1:8331",
                "--device",
                "metal",
                "--n-ctx",
                "16384",
                "--expert-placement",
                "device",
                "--worker",
                "10.0.0.5:9001",
                "--mmap",
                "--presence-penalty=-0.5",
                "--lora-scaled",
                "a.gguf",
                "0.5",
            ]
        );
    }

    #[test]
    fn backend_probe_needs_the_cuda_toolkit_for_cuda() {
        let gpu_only = parse_backend_probe("nvidia_gpu\nvulkan\n");
        assert_eq!(gpu_only.ready, vec![JoshuaBackend::Vulkan]);
        assert_eq!(gpu_only.missing_toolkit, vec![JoshuaBackend::Cuda]);
        assert!(gpu_only.recommended().is_empty());

        let cuda = parse_backend_probe("nvidia_gpu nvcc opencl");
        assert_eq!(cuda.ready, vec![JoshuaBackend::Cuda, JoshuaBackend::Opencl]);
        assert_eq!(cuda.recommended(), vec![JoshuaBackend::Cuda]);

        // A toolkit without a GPU builds nothing; unknown tokens are ignored.
        let none = parse_backend_probe("nvcc something-else");
        assert_eq!(none, JoshuaHostBackends::default());

        let mac = parse_backend_probe("metal");
        assert_eq!(mac.recommended(), vec![JoshuaBackend::Metal]);
    }

    #[test]
    fn each_build_launches_from_its_own_root() {
        let cuda = [JoshuaBackend::Vulkan, JoshuaBackend::Cuda];
        assert_eq!(build_root(&cuda), ".cargo/joshua-builds/cuda-vulkan");
        assert_eq!(build_root(&[]), ".cargo/joshua-builds/cpu");
        assert_ne!(build_root(&cuda), build_root(&[JoshuaBackend::Cuda]));

        // Two local instances with different builds run different executables.
        if std::env::var_os("HOME").is_some() {
            assert_ne!(
                resolve_local_joshua_binary(Some(&cuda)),
                resolve_local_joshua_binary(Some(&[]))
            );
        }

        // Remote: the build's bin comes first, and CUDA gets its loader path.
        let serve =
            build_remote_serve_command("$HOME/models", &["serve".into()], true, Some(&cuda));
        assert!(serve.starts_with("sh -c '"));
        assert!(serve.contains("export PATH=\"$HOME/.cargo/joshua-builds/cuda-vulkan/bin:"));
        assert!(serve.contains(CUDA_LIB));
        let cpu = build_remote_serve_command("$HOME/models", &["serve".into()], true, Some(&[]));
        assert!(cpu.contains("joshua-builds/cpu/bin") && !cpu.contains(CUDA_LIB));
        // An instance installed before per-build roots keeps the old lookup.
        let legacy = build_remote_serve_command("$HOME/models", &["serve".into()], true, None);
        assert!(!legacy.contains("joshua-builds"));
    }

    #[test]
    fn an_instance_launches_its_install_or_a_matching_build() {
        let ssh = |endpoint: &str, remote_port| JoshuaHost::Ssh {
            endpoint: endpoint.to_owned(),
            remote_port,
        };
        assert!(same_account(&JoshuaHost::Local, &JoshuaHost::Local));
        assert!(same_account(&ssh("a@h", 1), &ssh("a@h", 2)));
        assert!(!same_account(&ssh("a@h", 1), &ssh("b@h", 1)));
        assert!(same_account(&ssh("ssh://a@h", 1), &ssh("ssh://a@h/", 2)));
        assert!(!same_account(
            &ssh("ssh://a@h", 1),
            &ssh("ssh://a@h:2222", 1)
        ));
        assert!(!same_account(&ssh("ssh://a@h", 1), &ssh("ssh://b@h/", 1)));
        assert!(!same_account(&JoshuaHost::Local, &ssh("a@h", 1)));

        let cuda = vec![JoshuaBackend::Cuda];
        // The recorded install wins over what would be built now.
        assert_eq!(
            launch_build(&JoshuaHost::Local, Some(&[]), Some(cuda.clone())),
            Some(vec![])
        );
        // Over SSH a matching build is tried first on PATH.
        assert_eq!(
            launch_build(&ssh("a@h", 1), None, Some(cuda.clone())),
            Some(cuda)
        );
        assert_eq!(launch_build(&ssh("a@h", 1), None, None), None);
        // Locally only an existing build is used; a missing one falls back.
        let unbuilt = vec![JoshuaBackend::Sycl, JoshuaBackend::Opencl];
        if !resolve_local_joshua_binary(Some(&unbuilt)).is_file() {
            assert_eq!(launch_build(&JoshuaHost::Local, None, Some(unbuilt)), None);
        }
    }

    #[test]
    fn the_remote_check_runs_the_exact_build_and_removes_it_only_after_it_ran() {
        let check = remote_verify_command(&[JoshuaBackend::Cuda]);
        assert!(check.starts_with("sh -c '") && check.ends_with('\''));
        assert!(check.contains("b=\"$HOME/.cargo/joshua-builds/cuda/bin/joshua\""));
        let removes = check.find("rm -f").unwrap();
        assert!(check.find("else").unwrap() < removes);
        assert!(check.contains(&format!("exit {REMOTE_BUILD_FAILED}")));
        assert_ne!(REMOTE_BUILD_FAILED, 255);

        // The build's own code is reported, not the wrapper's.
        let printed = format!(
            "error while loading shared libraries: libcudart.so.12\n{REMOTE_STATUS_PREFIX}127\n"
        );
        let (status, rest) = split_remote_status(&printed);
        assert_eq!(status, Some(127));
        assert!(rest.contains("libcudart") && !rest.contains(REMOTE_STATUS_PREFIX));
        let long = "x".repeat(MAX_DIAGNOSTIC * 2);
        assert_eq!(diagnostic_tail(&long).len(), MAX_DIAGNOSTIC);
    }

    #[test]
    fn install_args_enable_each_chosen_backend_once() {
        let cpu = install_args(false, &[]);
        let at = cpu.iter().position(|a| a == "--features").unwrap();
        assert_eq!(cpu[at + 1], "distributed,tls");
        let args = install_args(
            true,
            &[
                JoshuaBackend::Vulkan,
                JoshuaBackend::Cuda,
                JoshuaBackend::Vulkan,
            ],
        );
        let at = args.iter().position(|a| a == "--features").unwrap();
        assert_eq!(args[at + 1], "cuda,distributed,tls,vulkan");
        assert_eq!(args.last().map(String::as_str), Some("--force"));
    }

    #[test]
    fn local_install_path_finds_cargo_and_the_cuda_toolkit() {
        let home = Path::new("/home/someone");
        let plain = local_install_path(home, false);
        let plain = plain.to_string_lossy();
        assert!(
            plain.starts_with("/home/someone/.cargo/bin:"),
            "cargo bin must lead PATH: {plain}"
        );
        assert!(!plain.contains(CUDA_BIN));

        let cuda = local_install_path(home, true);
        let cuda = cuda.to_string_lossy();
        assert!(cuda.starts_with("/home/someone/.cargo/bin:"));
        assert!(
            cuda.ends_with(&format!(":{CUDA_BIN}")),
            "CUDA toolkit must be on PATH: {cuda}"
        );
    }

    #[test]
    fn build_serve_args_defaults_the_context_window_when_unset() {
        // Joshua's own 4096-token default fails every run with "Prompt too long".
        for n_ctx in [None, Some(0)] {
            let args = build_serve_args(
                "/srv/models",
                8331,
                &JoshuaServeOptions {
                    n_ctx,
                    ..Default::default()
                },
            );
            let at = args.iter().position(|arg| arg == "--n-ctx").unwrap();
            assert_eq!(args[at + 1], DEFAULT_JOSHUA_N_CTX.to_string());
        }
    }

    #[test]
    fn build_serve_args_defaults_expert_placement_to_host() {
        // Joshua's `auto` uploads experts when the probe says the model fits;
        // host keeps a model larger than VRAM runnable with the GPU dense set.
        for placement in [None, Some(String::new()), Some("  ".into())] {
            let args = build_serve_args(
                "/srv/models",
                8331,
                &JoshuaServeOptions {
                    expert_placement: placement,
                    ..Default::default()
                },
            );
            let at = args
                .iter()
                .position(|arg| arg == "--expert-placement")
                .unwrap();
            assert_eq!(args[at + 1], DEFAULT_JOSHUA_EXPERT_PLACEMENT);
        }
        let args = build_serve_args(
            "/srv/models",
            8331,
            &JoshuaServeOptions {
                expert_placement: Some("auto".into()),
                ..Default::default()
            },
        );
        let at = args
            .iter()
            .position(|arg| arg == "--expert-placement")
            .unwrap();
        assert_eq!(args[at + 1], "auto");
    }

    #[test]
    fn scan_local_ggufs_finds_nested_files_and_extracts_quantization() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        let staged = dir
            .path()
            .join("openface-torrents")
            .join(Uuid::new_v4().to_string());
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(staged.join("unfinished.gguf"), b"partial").unwrap();
        let name_a = format!("a-{}-Q4_K_M.gguf", Uuid::new_v4().simple());
        let name_b = format!("b-{}-Q8_0.gguf", Uuid::new_v4().simple());
        std::fs::write(dir.path().join(&name_a), b"1234").unwrap();
        std::fs::write(nested.join(&name_b), b"12345678").unwrap();
        std::fs::write(dir.path().join("README.md"), b"ignored").unwrap();

        let models = scan_local_ggufs(dir.path());
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].quantization.as_deref(), Some("Q4_K_M"));
        assert_eq!(models[0].size_bytes, Some(4));
        assert_eq!(models[1].quantization.as_deref(), Some("Q8_0"));
        assert_eq!(models[1].size_bytes, Some(8));
    }

    #[test]
    fn scan_local_ggufs_excludes_companion_sidecars_and_trailing_splits() {
        let dir = tempfile::tempdir().unwrap();
        let tag = Uuid::new_v4().simple().to_string();

        // Companion files and trailing split shards must be ignored.
        let mtp_dir = dir.path().join(format!("org--{tag}--MTP"));
        std::fs::create_dir_all(&mtp_dir).unwrap();
        std::fs::write(mtp_dir.join(format!("mtp-{tag}-Q4_K_M.gguf")), b"draft").unwrap();
        std::fs::write(dir.path().join("mmproj-BF16.gguf"), b"proj").unwrap();
        std::fs::write(
            dir.path().join(format!("{tag}-BF16-00001-of-00003.gguf")),
            b"p1",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(format!("{tag}-BF16-00002-of-00003.gguf")),
            b"p2",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(format!("{tag}-BF16-00003-of-00003.gguf")),
            b"p3",
        )
        .unwrap();

        // A real GGUF v3 header for a standalone MTP sidecar (no blk.0.*) under
        // an ordinary filename must also be excluded by the header check.
        #[cfg(unix)]
        {
            fn write_str(buf: &mut Vec<u8>, s: &str) {
                buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
                buf.extend_from_slice(s.as_bytes());
            }
            let mut gguf = Vec::new();
            gguf.extend_from_slice(b"GGUF");
            gguf.extend_from_slice(&3u32.to_le_bytes());
            gguf.extend_from_slice(&1u64.to_le_bytes());
            gguf.extend_from_slice(&3u64.to_le_bytes());
            write_str(&mut gguf, "general.architecture");
            gguf.extend_from_slice(&8u32.to_le_bytes());
            write_str(&mut gguf, "qwen4exp");
            write_str(&mut gguf, "general.type");
            gguf.extend_from_slice(&8u32.to_le_bytes());
            write_str(&mut gguf, "model");
            write_str(&mut gguf, "qwen4exp.block_count");
            gguf.extend_from_slice(&4u32.to_le_bytes());
            gguf.extend_from_slice(&49u32.to_le_bytes());
            write_str(&mut gguf, "blk.48.nextn.eh_proj.weight");
            gguf.extend_from_slice(&1u32.to_le_bytes());
            gguf.extend_from_slice(&4u64.to_le_bytes());
            gguf.extend_from_slice(&0u32.to_le_bytes());
            gguf.extend_from_slice(&0u64.to_le_bytes());
            while !gguf.len().is_multiple_of(32) {
                gguf.push(0);
            }
            gguf.extend_from_slice(&[0u8; 16]);
            std::fs::write(
                dir.path().join(format!("innocent-{tag}-Q4_K_M.gguf")),
                &gguf,
            )
            .unwrap();

            // Conversely, a real runnable GGUF (with `blk.0.*`) placed inside
            // an `MTP/` subfolder must NOT be hidden by folder-name heuristics.
            let mut full_gguf = Vec::new();
            full_gguf.extend_from_slice(b"GGUF");
            full_gguf.extend_from_slice(&3u32.to_le_bytes());
            full_gguf.extend_from_slice(&1u64.to_le_bytes());
            full_gguf.extend_from_slice(&3u64.to_le_bytes());
            write_str(&mut full_gguf, "general.architecture");
            full_gguf.extend_from_slice(&8u32.to_le_bytes());
            write_str(&mut full_gguf, "qwen4exp");
            write_str(&mut full_gguf, "general.type");
            full_gguf.extend_from_slice(&8u32.to_le_bytes());
            write_str(&mut full_gguf, "model");
            write_str(&mut full_gguf, "qwen4exp.block_count");
            full_gguf.extend_from_slice(&4u32.to_le_bytes());
            full_gguf.extend_from_slice(&49u32.to_le_bytes());
            write_str(&mut full_gguf, "blk.0.attn_norm.weight");
            full_gguf.extend_from_slice(&1u32.to_le_bytes());
            full_gguf.extend_from_slice(&4u64.to_le_bytes());
            full_gguf.extend_from_slice(&0u32.to_le_bytes());
            full_gguf.extend_from_slice(&0u64.to_le_bytes());
            while !full_gguf.len().is_multiple_of(32) {
                full_gguf.push(0);
            }
            full_gguf.extend_from_slice(&[0u8; 16]);
            let user_mtp_dir = dir.path().join("MTP");
            std::fs::create_dir_all(&user_mtp_dir).unwrap();
            std::fs::write(
                user_mtp_dir.join(format!("full-{tag}-Q4_K_M.gguf")),
                &full_gguf,
            )
            .unwrap();
        }

        let models = scan_local_ggufs(dir.path());
        #[cfg(unix)]
        {
            assert_eq!(models.len(), 2);
            let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
            assert!(ids.contains(&format!("{tag}-BF16-00001-of-00003").as_str()));
            assert!(ids.contains(&format!("full-{tag}-Q4_K_M").as_str()));
        }
        #[cfg(not(unix))]
        {
            assert_eq!(models.len(), 1);
            assert_eq!(models[0].id, format!("{tag}-BF16-00001-of-00003"));
        }
    }

    #[tokio::test]
    async fn delete_model_file_removes_all_sibling_shards_of_a_split_model() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("split-sub");
        std::fs::create_dir_all(&sub).unwrap();
        let tag = Uuid::new_v4().simple().to_string();
        let other_tag = Uuid::new_v4().simple().to_string();

        let p1 = sub.join(format!("{tag}-BF16-00001-of-00003.gguf"));
        let p2 = sub.join(format!("{tag}-BF16-00002-of-00003.gguf"));
        let p3 = sub.join(format!("{tag}-BF16-00003-of-00003.gguf"));
        let keep = sub.join(format!("{other_tag}-BF16-00002-of-00003.gguf"));
        let diff_padding = sub.join(format!("{tag}-BF16-02-of-00003.gguf"));
        for file in [&p1, &p2, &p3, &keep, &diff_padding] {
            std::fs::write(file, b"shard").unwrap();
        }
        #[cfg(target_os = "linux")]
        let diff_case = {
            let path = sub.join(format!("{tag}-BF16-00002-of-00003.GGUF"));
            std::fs::write(&path, b"other-case").unwrap();
            path
        };

        delete_model_file(
            &JoshuaHost::Local,
            &dir.path().to_string_lossy(),
            &format!("split-sub/{tag}-BF16-00001-of-00003.gguf"),
        )
        .await
        .unwrap();

        assert!(!p1.exists(), "part 1 must be deleted");
        assert!(!p2.exists(), "part 2 must be deleted with part 1");
        assert!(!p3.exists(), "part 3 must be deleted with part 1");
        assert!(keep.is_file(), "unrelated model shard must remain intact");
        assert!(
            diff_padding.is_file(),
            "different shard padding must not be deleted"
        );
        #[cfg(target_os = "linux")]
        assert!(
            diff_case.is_file(),
            "different extension casing must not be deleted on case-sensitive fs"
        );

        // On case-insensitive volumes too, different prefix casing with
        // distinct shard indices must stay separate when deleting part 1.
        let ci_tag = Uuid::new_v4().simple().to_string();
        let lower_p1 = sub.join(format!("model-{ci_tag}-00001-of-00002.gguf"));
        let upper_p2 = sub.join(format!("Model-{ci_tag}-00002-of-00002.gguf"));
        std::fs::write(&lower_p1, b"lower").unwrap();
        std::fs::write(&upper_p2, b"upper").unwrap();
        delete_model_file(
            &JoshuaHost::Local,
            &dir.path().to_string_lossy(),
            &format!("split-sub/model-{ci_tag}-00001-of-00002.gguf"),
        )
        .await
        .unwrap();
        assert!(!lower_p1.exists(), "lowercase part 1 must be deleted");
        assert!(
            upper_p2.is_file(),
            "differently cased prefix shard must not be deleted"
        );

        // If a sibling fails validation (e.g. directory at a sibling path),
        // part 1 must remain intact so the user can retry after fixing it.
        let retry_tag = Uuid::new_v4().simple().to_string();
        let rp1 = sub.join(format!("{retry_tag}-BF16-00001-of-00002.gguf"));
        let rp2_dir = sub.join(format!("{retry_tag}-BF16-00002-of-00002.gguf"));
        std::fs::write(&rp1, b"shard1").unwrap();
        std::fs::create_dir(&rp2_dir).unwrap();
        let err = delete_model_file(
            &JoshuaHost::Local,
            &dir.path().to_string_lossy(),
            &format!("split-sub/{retry_tag}-BF16-00001-of-00002.gguf"),
        )
        .await;
        assert!(err.is_err());
        assert!(
            rp1.is_file(),
            "part 1 must remain intact when sibling validation fails"
        );

        let remote_cmd = build_remote_delete_command(
            "$HOME/models",
            &format!("split-sub/{tag}-BF16-00001-of-00003.gguf"),
        );
        let t1 = remote_cmd
            .find(&format!("\"$parent/{tag}-BF16-00001-of-00003.gguf\""))
            .expect("remote cmd must include part 1");
        let t2 = remote_cmd
            .find(&format!("\"$parent/{tag}-BF16-00002-of-00003.gguf\""))
            .expect("remote cmd must include part 2");
        let t3 = remote_cmd
            .find(&format!("\"$parent/{tag}-BF16-00003-of-00003.gguf\""))
            .expect("remote cmd must include part 3");
        assert!(
            t2 < t1 && t3 < t1,
            "remote cmd must delete siblings before part 1"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delete_model_file_unlinks_symlink_alias_without_removing_original() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.gguf");
        let alias = dir.path().join("alias.gguf");
        std::fs::write(&original, b"weights").unwrap();
        std::os::unix::fs::symlink(&original, &alias).unwrap();

        delete_model_file(
            &JoshuaHost::Local,
            &dir.path().to_string_lossy(),
            "alias.gguf",
        )
        .await
        .unwrap();

        assert!(!alias.exists() && alias.symlink_metadata().is_err());
        assert!(original.is_file(), "original GGUF must remain intact");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delete_model_file_blocks_parent_symlink_escape() {
        let models = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("secret.gguf");
        std::fs::write(&victim, b"do-not-delete").unwrap();
        std::os::unix::fs::symlink(outside.path(), models.path().join("escape")).unwrap();

        let err = delete_model_file(
            &JoshuaHost::Local,
            &models.path().to_string_lossy(),
            "escape/secret.gguf",
        )
        .await;
        assert!(err.is_err());
        assert!(victim.is_file(), "outside file must not be deleted");
    }

    #[test]
    fn remote_commands_include_cargo_path_supervision_and_symlink_guards() {
        let serve = build_remote_serve_command("$HOME/models", &["serve".into()], true, None);
        assert!(serve.contains("PATH=\"$HOME/.cargo/bin:$PATH\""));
        assert!(
            serve
                .contains("unset JOSHUA_API_KEY JOSHUA_MODEL_PATH JOSHUA_TLS_CERT JOSHUA_TLS_KEY;")
        );
        assert!(serve.contains("mkdir -p \"$HOME/models\" || exit;"));
        assert!(serve.contains(&format!(
            "export JOSHUA_PREFILL_CHUNK=\"${{JOSHUA_PREFILL_CHUNK:-{DEFAULT_JOSHUA_PREFILL_CHUNK}}}\";"
        )));
        assert!(serve.contains("cat >/dev/null"));
        assert!(serve.contains("kill $pid"));

        let serve_with_cred =
            build_remote_serve_command("$HOME/models", &["serve".into()], false, None);
        assert!(!serve_with_cred.contains("JOSHUA_API_KEY"));
        assert!(
            serve_with_cred.contains("unset JOSHUA_MODEL_PATH JOSHUA_TLS_CERT JOSHUA_TLS_KEY;")
        );

        let local_unauth = build_local_serve_command(
            "/srv/models",
            8331,
            &JoshuaServeOptions::default(),
            true,
            None,
        );
        assert!(
            local_unauth
                .as_std()
                .get_envs()
                .any(|(k, v)| k == "JOSHUA_API_KEY" && v.is_none()),
            "unauthenticated local Joshua must remove inherited JOSHUA_API_KEY"
        );
        let local_auth = build_local_serve_command(
            "/srv/models",
            8331,
            &JoshuaServeOptions::default(),
            false,
            None,
        );
        assert!(
            !local_auth
                .as_std()
                .get_envs()
                .any(|(k, v)| k == "JOSHUA_API_KEY" && v.is_none()),
            "credential-configured local Joshua should not remove JOSHUA_API_KEY"
        );
        // Whatever the credential, the gateway's own startup model and TLS
        // settings never reach a managed server.
        for name in INHERITED_MANAGED_ENV {
            assert!(
                local_auth
                    .as_std()
                    .get_envs()
                    .any(|(k, v)| k == name && v.is_none()),
                "{name} must be removed"
            );
        }

        let del = build_remote_delete_command("$HOME/models", "sub/a.gguf");
        assert!(del.contains("cd -P"));
        assert!(del.contains("pwd -P"));
        assert!(del.contains("case \"$parent\""));

        let up = build_remote_upload_command("$HOME/models", "repo", "a.gguf", false, 5);
        assert!(up.contains("mktemp"));
        assert!(up.contains("[ ! -L \"$dest\" ]"));
        assert!(up.contains("mv -n"));
    }

    #[test]
    fn external_prefill_chunk_default_respects_host_env_and_instance_flags() {
        let prefill_env = |cmd: &Command| {
            cmd.as_std()
                .get_envs()
                .find(|(k, _)| *k == "JOSHUA_PREFILL_CHUNK")
                .and_then(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
        };

        // Host env unset or blank -> fallback to Agent 206's default.
        for host_env in [None, Some(std::ffi::OsStr::new("  "))] {
            let mut cmd = Command::new("joshua");
            apply_local_prefill_chunk_default(&mut cmd, &JoshuaServeOptions::default(), host_env);
            assert_eq!(
                prefill_env(&cmd).as_deref(),
                Some(DEFAULT_JOSHUA_PREFILL_CHUNK.to_string().as_str())
            );
        }

        // Host env set -> preserve the operator's setting rather than overriding.
        let mut inherited = Command::new("joshua");
        apply_local_prefill_chunk_default(
            &mut inherited,
            &JoshuaServeOptions::default(),
            Some(std::ffi::OsStr::new("256")),
        );
        assert_eq!(prefill_env(&inherited), None);

        // Instance flag explicitly set -> leave env alone so the CLI flag wins.
        let with_flag = JoshuaServeOptions {
            flags: Some(vec![JoshuaFlag {
                name: "prefill-chunk".into(),
                values: vec!["1024".into()],
            }]),
            ..Default::default()
        };
        let mut flagged = Command::new("joshua");
        apply_local_prefill_chunk_default(&mut flagged, &with_flag, None);
        assert_eq!(prefill_env(&flagged), None);

        // Remote POSIX shell fallback preserves non-empty JOSHUA_PREFILL_CHUNK
        // and falls back to DEFAULT_JOSHUA_PREFILL_CHUNK when unset or empty.
        #[cfg(unix)]
        {
            let snippet = format!(
                "export JOSHUA_PREFILL_CHUNK=\"${{JOSHUA_PREFILL_CHUNK:-{DEFAULT_JOSHUA_PREFILL_CHUNK}}}\"; printf %s \"$JOSHUA_PREFILL_CHUNK\""
            );
            let fallback = std::process::Command::new("sh")
                .args(["-c", &snippet])
                .env_remove("JOSHUA_PREFILL_CHUNK")
                .output()
                .unwrap();
            assert!(fallback.status.success());
            assert_eq!(
                String::from_utf8_lossy(&fallback.stdout),
                DEFAULT_JOSHUA_PREFILL_CHUNK.to_string()
            );

            let preserved = std::process::Command::new("sh")
                .args(["-c", &snippet])
                .env("JOSHUA_PREFILL_CHUNK", "256")
                .output()
                .unwrap();
            assert!(preserved.status.success());
            assert_eq!(String::from_utf8_lossy(&preserved.stdout), "256");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_upload_lands_in_the_model_folder_and_keeps_an_existing_tokenizer() {
        async fn upload(root: &Path, file: &str, existing_ok: bool, body: &str) -> bool {
            use tokio::io::AsyncWriteExt as _;
            let cmd = build_remote_upload_command(
                &root.display().to_string(),
                "Repo-GGUF",
                file,
                existing_ok,
                body.len() as u64 + u64::from(body.ends_with('!')),
            );
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(body.as_bytes()).await.unwrap();
            drop(stdin);
            child.wait().await.unwrap().success()
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("models");
        let folder = root.join("Repo-GGUF");

        // A transfer cut short (fewer bytes than expected) publishes nothing.
        assert!(!upload(&root, "m.gguf", false, "short!").await);
        assert!(!folder.join("m.gguf").exists());
        assert!(upload(&root, "m.gguf", false, "model").await);
        assert_eq!(
            std::fs::read_to_string(folder.join("m.gguf")).unwrap(),
            "model"
        );
        assert!(
            !upload(&root, "m.gguf", false, "other").await,
            "a model is never replaced"
        );

        assert!(upload(&root, TOKENIZER_FILE, true, "first").await);
        assert!(upload(&root, TOKENIZER_FILE, true, "second").await);
        assert_eq!(
            std::fs::read_to_string(folder.join(TOKENIZER_FILE)).unwrap(),
            "first",
            "an existing tokenizer is kept"
        );
        let leftovers = std::fs::read_dir(&folder)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".a206-upload")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[tokio::test]
    async fn an_install_becomes_the_newest_commit() {
        let built = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
        note_latest_commit(built);
        assert_eq!(
            latest_commit().await.as_deref(),
            Some(&*built.to_ascii_lowercase())
        );
    }

    #[test]
    fn cargo_records_the_installed_commit() {
        let manifest = r#"{"installs":{"other 1.0.0 (registry+https://x)":{},"joshua 0.1.0 (git+https://github.com/rexlunae/joshua#0123456789ABCDEF0123456789abcdef01234567)":{"bins":["joshua"]}}}"#;
        assert_eq!(
            installed_commit(manifest).as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(
            installed_commit(r#"{"installs":{"joshua 0.1.0 (path+file:///x)":{}}}"#),
            None
        );
        assert_eq!(installed_commit("not json"), None);
    }

    #[test]
    fn hub_models_get_a_folder_named_after_their_repository() {
        assert_eq!(
            hub_model_folder("Qwen/Qwen4-35B-A3B-GGUF", "q.gguf").as_deref(),
            Some("Qwen--Qwen4-35B-A3B-GGUF")
        );
        assert_eq!(
            hub_model_folder("/ns/name/", "q.gguf").as_deref(),
            Some("ns--name")
        );
        assert_ne!(
            hub_model_folder("alice/Models", "m.gguf"),
            hub_model_folder("bob/Models", "m.gguf")
        );
        // Each directory may bring its own tokenizer, so each gets a folder.
        assert_eq!(
            hub_model_folder("team/models", "v1/alpha.gguf").as_deref(),
            Some("team--models--v1")
        );
        assert_eq!(
            hub_model_folder("team/models", "v2/q/beta.gguf").as_deref(),
            Some("team--models--v2--q")
        );
        // Dotted, ambiguous or long directories get a stable hashed name.
        for dir in [".variants", "v1..v2", "a--b", &"d".repeat(200)] {
            let path = format!("{dir}/m.gguf");
            let folder = hub_model_folder("team/models", &path).expect(dir);
            assert!(
                folder.starts_with("team--models--") && folder.len() <= 128,
                "{folder}"
            );
            assert!(valid_filename(&folder));
            assert_eq!(
                hub_model_folder("team/models", &path).as_deref(),
                Some(folder.as_str())
            );
        }
        assert_ne!(
            hub_model_folder("team/models", &format!("{}x/m.gguf", "d".repeat(200))),
            hub_model_folder("team/models", &format!("{}y/m.gguf", "d".repeat(200))),
            "distinct long paths sharing a prefix stay apart"
        );
        assert_ne!(
            hub_model_folder("team/models", "a--b/m.gguf"),
            hub_model_folder("team/models", "a/b/m.gguf")
        );
        for bad in [
            "ns/...",
            "ns/.hidden",
            "ns/a b",
            "a--b/c",
            "a/b--c",
            ".ns/x",
            "name",
        ] {
            assert_eq!(hub_model_folder(bad, "m.gguf"), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_supervisor_terminates_child_on_stdin_eof() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join(".cargo/bin");
        let models_dir = dir.path().join("models");
        let pid_file = dir.path().join("child.pid");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fake_joshua = bin_dir.join("joshua");
        std::fs::write(
            &fake_joshua,
            format!(
                "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 60\n",
                pid_file.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_joshua, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cmd_str = build_remote_serve_command(
            &models_dir.to_string_lossy(),
            &["serve".into()],
            true,
            None,
        );
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(&cmd_str)
            .env("HOME", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();

        // Wait for fake joshua to record its exact PID.
        let child_pid: i32 = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Ok(text) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = text.trim().parse::<i32>()
                {
                    return pid;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("fake joshua did not write its PID");

        // Closing stdin must terminate the launched child, not leave it orphaned.
        drop(stdin);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .expect("supervisor did not exit after stdin EOF")
            .unwrap();

        let still_alive = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let status = Command::new("kill")
                    .args(["-0", &child_pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await
                    .unwrap();
                if !status.success() {
                    return false;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or(true);
        assert!(
            !still_alive,
            "launched child PID {child_pid} remained alive after supervisor stdin EOF"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_instance_if_generation_ignores_replacement_process() {
        let id = Id::new_v4();
        let mut manager = Manager::default();
        let child = Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        manager.next_generation = 2;
        manager.processes.insert(
            id,
            ManagedProcess {
                kind: ManagedKind::Child { child, stdin: None },
                label: "replacement".into(),
                port: 18331,
                generation: 2,
            },
        );
        // Stale generation 1 must not stop generation 2.
        assert!(!manager.stop_instance_if_generation(id, 1).await.unwrap());
        assert_eq!(manager.current_generation(id), Some(2));
        assert!(manager.check_instance(id).unwrap().is_some());
        // Matching generation 2 stops cleanly.
        assert!(manager.stop_instance_if_generation(id, 2).await.unwrap());
        assert_eq!(manager.current_generation(id), None);
    }
}
