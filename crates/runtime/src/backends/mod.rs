//! External agent runtimes never inherit ambient configuration or credentials.
//! Codex and Claude Agent run on an Agent 206 provider through the credential
//! proxy; an ACP agent runs under its vendor's own sign-in, which it keeps in
//! a private profile that Agent 206 never reads.
mod acp;
mod claude;
mod codex;
mod detect;
mod isolation;
mod login;
pub use detect::detect;
pub use login::{LoginSession, login, start_session as start_login_session};
pub(crate) mod proxy;
mod rpc;
pub(crate) mod vendor_proxy;
use crate::error::check;
use a206_core::*;
use std::path::Path;
use tokio::sync::mpsc;

/// Why an external coding backend could not be configured, launched or run.
/// Which path could not be resolved when preparing or launching a coding backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingPath {
    InstallDir,
    Executable,
    AdapterScript,
    LoginProgram,
    LoginEntryScript,
    ProjectDir,
    ApplicationState,
}
impl MissingPath {
    /// Whether this path belongs to the configured coding backend's own
    /// installation rather than a project checkout or gateway state directory.
    pub fn is_backend_installation(self) -> bool {
        matches!(
            self,
            Self::InstallDir
                | Self::Executable
                | Self::AdapterScript
                | Self::LoginProgram
                | Self::LoginEntryScript
        )
    }
}
impl std::fmt::Display for MissingPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InstallDir => "backend installation directory",
            Self::Executable => "backend executable",
            Self::AdapterScript => "adapter entry point",
            Self::LoginProgram => "agent sign-in program",
            Self::LoginEntryScript => "agent entry script",
            Self::ProjectDir => "project directory",
            Self::ApplicationState => "application state",
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("Agent 206 does not need an external runtime")]
    Native,
    #[error("backend paths must be absolute and contain no control characters")]
    Path,
    #[error("Claude Agent needs a JavaScript ACP adapter entry point; Codex takes none")]
    Adapter,
    #[error("wrong coding backend configuration")]
    WrongBackend,
    #[error(
        "coding backends require the isolated credential broker for authenticated providers; it is not connected yet"
    )]
    Credentialed,
    #[error("selected provider protocol is incompatible with this coding backend")]
    Protocol,
    #[error(
        "external backend delegation is unavailable until per-child backend policy is implemented"
    )]
    Delegation,
    #[error("backend model metadata does not match its provider selection")]
    ModelMismatch,
    #[error("model not selected")]
    NoModel,
    #[error("backend transcript exceeds its input limit")]
    TranscriptTooLarge,
    #[error("{what} ({}) is missing or inaccessible", path.display())]
    Missing {
        what: MissingPath,
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{0}")]
    Placement(&'static str),
    #[error("could not prepare the backend sandbox")]
    Setup(#[source] std::io::Error),
    #[error("could not write the backend configuration")]
    Configuration(#[source] toml::ser::Error),
    #[error("backend paths must be UTF-8")]
    NonUtf8Path,
    #[error(
        "external coding backends are disabled on this platform until equivalent OS filesystem and network isolation is implemented"
    )]
    Unsupported,
    #[error("could not start isolated backend")]
    Spawn(#[source] std::io::Error),
    #[error("could not give the sign-in program a terminal")]
    Terminal(#[source] std::io::Error),
    #[error("could not prepare the backend's OS isolation")]
    Sandbox(#[from] a206_sandbox::SandboxError),
    #[error(transparent)]
    SandboxStart(#[from] crate::sandbox::StartError),
    #[error(transparent)]
    Programs(#[from] crate::exec_tool::programs::ProgramsError),
    #[error("backend has no usable process ID")]
    ProcessId,
    #[error("could not start the backend's credential proxy")]
    Proxy(#[source] std::io::Error),
    #[error("backend protocol connection failed")]
    Io(#[source] std::io::Error),
    #[error("backend closed its protocol connection")]
    Closed,
    #[error("backend exceeded its protocol output limit")]
    OutputLimit,
    #[error("backend sent invalid JSON")]
    Json(#[source] serde_json::Error),
    #[error("{0}")]
    Malformed(&'static str),
    #[error("Codex rejected {method}")]
    Rejected { method: &'static str },
    #[error("{backend} did not complete this turn; inspect the backend activity")]
    Incomplete { backend: String },
    #[error("{backend} completed without a text response{}", format_empty_context(.detail.as_deref(), .blocked_hosts))]
    Empty {
        backend: String,
        detail: Option<String>,
        blocked_hosts: Vec<String>,
    },
    #[error("backend message exceeds the conversation limit")]
    MessageTooLarge,
    #[error("{agent} ACP session failed")]
    Acp {
        agent: String,
        // Boxed: the protocol error is large beside every other variant.
        #[source]
        source: Box<agent_client_protocol::Error>,
    },
    #[error(
        "{agent} is not signed in; run `agent206 backend login` for it on the gateway's computer"
    )]
    SignInRequired { agent: String },
    #[error("an ACP agent runs on your own sign-in, so a messenger conversation cannot use it")]
    SharedSignIn,
    #[error("ACP agent configuration is invalid")]
    Agent(#[from] AcpAgentError),
    #[error("ACP agent {0:?} is not configured")]
    UnknownAgent(String),
    #[error("coding backend exceeded its ten-minute run limit")]
    Timeout(#[source] tokio::time::error::Elapsed),
    #[error("coding backend cancelled")]
    Cancelled,
    #[error("sign-in input exceeds the 4 KiB limit")]
    LoginInputTooLarge,
    #[error("sign-in session has already ended")]
    LoginEnded,
    #[error("backend output lock poisoned")]
    Poisoned,
}
impl BackendError {
    /// Whether this failure came from resolving the coding backend's own
    /// executable, installation folder, or adapter script (and not a missing
    /// project folder or unrelated error).
    pub fn is_backend_path_failure(&self) -> bool {
        matches!(
            self,
            Self::Missing { what, source, .. }
                if what.is_backend_installation()
                    && matches!(
                        source.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                    )
        )
    }
}
impl crate::error::Classified for BackendError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Native
            | Self::Path
            | Self::Adapter
            | Self::WrongBackend
            | Self::Protocol
            | Self::ModelMismatch
            | Self::NoModel
            | Self::TranscriptTooLarge
            | Self::Placement(_)
            | Self::NonUtf8Path => ErrorKind::InvalidRequest,
            // Absent and unreadable paths need different recovery; the I/O cause decides.
            Self::Missing { .. } => return None,
            Self::Credentialed | Self::Delegation | Self::Unsupported | Self::Spawn(_) => {
                ErrorKind::Unavailable
            }
            // The sandbox's own error knows its kind.
            Self::Sandbox(_) => return None,
            Self::SandboxStart(error) => return crate::error::classify(error),
            Self::Programs(error) => return crate::error::classify(error),
            Self::Setup(_)
            | Self::Terminal(_)
            | Self::Configuration(_)
            | Self::ProcessId
            | Self::Proxy(_)
            | Self::Poisoned => ErrorKind::Internal,
            Self::Io(_)
            | Self::Closed
            | Self::OutputLimit
            | Self::Json(_)
            | Self::Malformed(_)
            | Self::Rejected { .. }
            | Self::Acp { .. } => ErrorKind::Protocol,
            Self::SignInRequired { .. } => ErrorKind::Unavailable,
            Self::Agent(_) | Self::UnknownAgent(_) | Self::LoginInputTooLarge => {
                ErrorKind::InvalidRequest
            }
            Self::LoginEnded => ErrorKind::Conflict,
            Self::SharedSignIn => ErrorKind::PermissionDenied,
            Self::Incomplete { .. } | Self::Empty { .. } | Self::MessageTooLarge => {
                ErrorKind::Provider
            }
            Self::Timeout(_) => ErrorKind::Timeout,
            Self::Cancelled => ErrorKind::Cancelled,
        })
    }
}
/// The most base64 image bytes one backend prompt carries. The backend sends
/// them with every model request of its turn, through the credential proxy,
/// whose request limit leaves room for the transcript beside them.
const IMAGE_BUDGET: usize = 8 * 1024 * 1024;
/// The most transcript text one backend prompt carries.
const TRANSCRIPT_LIMIT: usize = 2 * 1024 * 1024;
type Result<T, E = BackendError> = std::result::Result<T, E>;
pub enum Progress {
    /// The whole reply text so far (external backends).
    Text(String),
    /// Text appended to the reply (native provider streams).
    Delta(String),
    /// Reasoning text appended to the reply's reasoning (native provider
    /// streams), shown apart from the reply and never sent to a model.
    /// `shortened` is set once reasoning beyond the kept limit was dropped,
    /// with whatever part of this delta still fit.
    Reasoning {
        text: String,
        shortened: bool,
    },
    Activity(String),
}
pub fn validate_config(config: &BackendConfig) -> Result<()> {
    check(config.kind != CodingBackend::Native, BackendError::Native)?;
    for path in [&config.executable, &config.runtime_root]
        .into_iter()
        .chain(config.adapter_script.iter())
    {
        check(
            Path::new(path).is_absolute() && !path.chars().any(char::is_control),
            BackendError::Path,
        )?;
    }
    // Claude Agent runs its adapter's entry script with Node; an ACP agent
    // may name one for its executable to run, so an npm agent starts from
    // the Node in its installation rather than a `#!/usr/bin/env` launcher,
    // which the sandbox cannot run without command access.
    check(
        match config.kind {
            CodingBackend::ClaudeAgent => config.adapter_script.is_some(),
            CodingBackend::Acp => true,
            _ => config.adapter_script.is_none(),
        },
        BackendError::Adapter,
    )?;
    match (&config.agent, config.kind) {
        (Some(agent), CodingBackend::Acp) => agent.validate()?,
        (None, CodingBackend::Acp) | (Some(_), _) => return Err(BackendError::WrongBackend),
        (None, _) => {}
    }
    Ok(())
}

/// Verify that a newly added or edited coding backend's paths exist and are
/// safe to mount on this gateway host before saving them to settings.
///
/// Matches the runtime checks enforced at launch in `isolation.rs`: the
/// installation directory must exist as a directory without enclosing `$HOME`
/// or Agent 206's private state root, the executable must be an executable
/// regular file inside that directory, and any adapter script must be a
/// regular file inside that directory.
pub fn validate_installed_paths(config: &BackendConfig, state_root: &Path) -> Result<()> {
    validate_config(config)?;
    let missing = |what: MissingPath, path: &Path| {
        let path = path.to_path_buf();
        move |source| BackendError::Missing { what, path, source }
    };
    let root = std::fs::canonicalize(&config.runtime_root).map_err(missing(
        MissingPath::InstallDir,
        Path::new(&config.runtime_root),
    ))?;
    check(
        root.is_dir(),
        BackendError::Placement("backend installation path must be a directory"),
    )?;
    let executable = std::fs::canonicalize(&config.executable).map_err(missing(
        MissingPath::Executable,
        Path::new(&config.executable),
    ))?;
    check(
        executable.is_file() && executable.starts_with(&root),
        BackendError::Placement("executable must be a file inside its installation directory"),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(&executable)
            .map_err(missing(MissingPath::Executable, &executable))?;
        check(
            meta.permissions().mode() & 0o111 != 0,
            BackendError::Placement("backend executable must have execute permission"),
        )?;
    }
    let state_root = std::fs::canonicalize(state_root).unwrap_or_else(|_| state_root.to_path_buf());
    check(
        !state_root.starts_with(&root) && !root.starts_with(&state_root),
        BackendError::Placement(
            "backend installation must be separate from private application state",
        ),
    )?;
    if let Some(home) = std::env::var_os("HOME") {
        let home_path = Path::new(&home);
        let home_canon = std::fs::canonicalize(home_path).unwrap_or_else(|_| home_path.to_owned());
        check(
            !home_canon.starts_with(&root),
            BackendError::Placement(
                "backend installation directory must not expose the user's home directory",
            ),
        )?;
    }
    if let Some(script_path) = &config.adapter_script {
        let script = std::fs::canonicalize(script_path)
            .map_err(missing(MissingPath::AdapterScript, Path::new(script_path)))?;
        check(
            script.is_file() && script.starts_with(&root),
            BackendError::Placement("adapter script must be inside its installation directory"),
        )?;
    }
    Ok(())
}
fn format_empty_context(detail: Option<&str>, hosts: &[String]) -> String {
    let mut parts = Vec::new();
    if let Some(detail) = detail.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(detail.to_owned());
    }
    if !hosts.is_empty() {
        // A refused permission explains an empty reply by itself; hosts the
        // agent was kept from beside it (telemetry, avatars) are listed
        // without sending the user to widen the allowlist.
        let refused = detail.is_some_and(|detail| detail.starts_with("permission refused for "));
        parts.push(if refused {
            format!("also blocked connections to: {}", hosts.join(", "))
        } else {
            format!(
                "blocked connections to: {}; add needed hosts in Settings → Providers",
                hosts.join(", ")
            )
        });
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join("; "))
    }
}

/// Tell an ACP agent which workspace and tool grants apply so it answers in
/// text instead of ending the turn after a rejected permission request.
fn acp_grant_notice(
    workspace: Option<&Path>,
    grants: &std::collections::BTreeSet<Capability>,
) -> String {
    const ACP_CAPS: [(Capability, &str); 4] = [
        (Capability::ReadWorkspace, "read workspace"),
        (Capability::WriteWorkspace, "write workspace"),
        (Capability::Execute, "execute commands"),
        (Capability::Network, "fetch/network"),
    ];
    let mut notice = String::new();
    if workspace.is_none() {
        notice.push_str("No project workspace is attached to this conversation.\n");
    }
    let mut granted = Vec::new();
    let mut ungranted = Vec::new();
    for (cap, label) in ACP_CAPS {
        if grants.contains(&cap) {
            granted.push(label);
        } else {
            ungranted.push(label);
        }
    }
    if granted.is_empty() {
        notice.push_str(
            "Granted tools for this conversation: none. Do not invoke workspace, file, shell, or fetch tools; answer directly in text and tell the user if you need a project folder or tool grants.\n",
        );
    } else {
        notice.push_str(&format!(
            "Granted tools for this conversation: {}.\n",
            granted.join(", ")
        ));
        if !ungranted.is_empty() {
            notice.push_str(&format!(
                "Not granted (permission requests will be rejected): {}. Do not invoke those tools; answer directly in text and tell the user if you need them granted.\n",
                ungranted.join(", ")
            ));
        }
    }
    notice
}

/// The configuration a thread runs on an ACP agent with, checked.
pub fn validate_acp_selection<'a>(
    backends: &'a [BackendConfig],
    thread: &Thread,
) -> Result<&'a BackendConfig> {
    check(
        thread.backend == CodingBackend::Acp,
        BackendError::WrongBackend,
    )?;
    let agent = thread.acp_agent.as_deref().unwrap_or_default();
    let backend = backends
        .iter()
        .find(|backend| backend.serves(CodingBackend::Acp, Some(agent)))
        .ok_or_else(|| BackendError::UnknownAgent(agent.to_owned()))?;
    validate_config(backend)?;
    check(thread.parent.is_none(), BackendError::Delegation)?;
    // A sign-in serves only its owner, never the people in a chat.
    check(thread.chat.is_none(), BackendError::SharedSignIn)?;
    Ok(backend)
}
/// Where the ACP agent `agent` keeps its own sign-in and settings: beside
/// the gateway's state directory, never inside it, since every sandbox
/// hides that.
pub fn acp_profile(state_root: &Path, agent: &str) -> std::path::PathBuf {
    let mut name = state_root
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_else(|| "agent206".into());
    name.push("-acp-agents");
    state_root.with_file_name(name).join(agent)
}
pub fn validate_selection(
    config: &ProviderConfig,
    thread: &Thread,
    backend: &BackendConfig,
) -> Result<()> {
    validate_config(backend)?;
    check(backend.kind == thread.backend, BackendError::WrongBackend)?;
    check(config.credential.is_none(), BackendError::Credentialed)?;
    check(
        match thread.backend {
            CodingBackend::Codex => config.api == ProviderApi::OpenAi,
            CodingBackend::ClaudeAgent => config.api == ProviderApi::Anthropic,
            CodingBackend::Native | CodingBackend::Acp => false,
        },
        BackendError::Protocol,
    )?;
    check(thread.parent.is_none(), BackendError::Delegation)?;
    Ok(())
}
/// The Agent 206 provider and model a proxied backend runs on.
pub struct Selection<'a> {
    pub config: &'a ProviderConfig,
    pub info: &'a ModelInfo,
    /// Counts the model requests the backend sent to the provider.
    pub dispatched: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// In-process handle when `config` points at an embedded Joshua instance.
    pub embedded: Option<crate::joshua::EmbeddedHandle>,
}
pub struct Run<'a> {
    /// The provider and model, for Codex and Claude Agent; `None` for an ACP
    /// agent, which uses its own sign-in and its own model choice.
    pub selection: Option<Selection<'a>>,
    pub thread: &'a Thread,
    pub prompt: &'a str,
    /// The bytes of the images the thread's history holds, from
    /// [`crate::provider::ImageData::load`].
    pub images: &'a crate::provider::ImageData,
    pub backend: &'a BackendConfig,
    pub workspace: Option<&'a Path>,
    pub state_root: &'a Path,
    /// The settings' program directories, when the backend opts in.
    pub programs: &'a [std::path::PathBuf],
    pub progress: mpsc::Sender<Progress>,
    pub cancel: tokio_util::sync::CancellationToken,
}
pub async fn complete(run: Run<'_>) -> Result<(String, Usage)> {
    let Run {
        selection,
        thread,
        prompt,
        images,
        backend,
        workspace,
        state_root,
        programs,
        progress,
        cancel,
    } = run;
    let agent = match &selection {
        Some(Selection { config, info, .. }) => {
            validate_selection(config, thread, backend)?;
            check(
                thread.model.as_ref() == Some(&info.key) && info.key.provider == config.id,
                BackendError::ModelMismatch,
            )?;
            None
        }
        None => {
            let agent = validate_acp_selection(std::slice::from_ref(backend), thread)?
                .agent
                .clone()
                .ok_or(BackendError::WrongBackend)?;
            Some(agent)
        }
    };
    // A coding runtime gets only an effort the listing still offers, as a
    // native request does (RUN-092); the conversation keeps its own choice.
    let filtered;
    let thread = match &selection {
        Some(Selection { info, .. })
            if thread.effort.is_some()
                && crate::provider::offered_effort(thread.effort.as_deref(), info).is_none() =>
        {
            filtered = Thread {
                effort: None,
                ..thread.clone()
            };
            &filtered
        }
        _ => thread,
    };
    let mut input = transcript(thread)?;
    // Only the message being answered sends its images; earlier ones are
    // named in the transcript.
    let (images, notes) = answered(thread)
        .map(|message| images.for_backend(message, IMAGE_BUDGET))
        .unwrap_or_default();
    input.push_str(&notes);
    let proxy = match selection {
        Some(Selection {
            config,
            info,
            dispatched,
            embedded,
        }) => Some(
            proxy::Proxy::start(config.clone(), info.clone(), dispatched, embedded)
                .await
                .map_err(BackendError::Proxy)?,
        ),
        None => None,
    };
    let blocked_hosts = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let tunnels = match &agent {
        Some(agent) => {
            let (refused, mut reports) = mpsc::channel::<String>(8);
            let tunnels = vendor_proxy::VendorProxy::start(agent.hosts.clone(), refused)
                .await
                .map_err(BackendError::Proxy)?;
            let progress = progress.clone();
            let blocked_hosts = blocked_hosts.clone();
            let agent_id = agent.id.clone();
            // Ends when the proxy, which holds the sender, is dropped.
            let forward = tokio::spawn(async move {
                while let Some(host) = reports.recv().await {
                    tracing::warn!(
                        agent = %agent_id,
                        host = %host,
                        "refused ACP agent connection to unlisted host"
                    );
                    if let Ok(mut list) = blocked_hosts.lock()
                        && list.len() < 8
                        && !list.contains(&host)
                    {
                        list.push(host.clone());
                    }
                    // Progress is advisory: a full or closed channel drops it.
                    progress
                        .try_send(Progress::Activity(format!(
                            "Refused a connection to {host}, which is not one of this agent's hosts"
                        )))
                        .ignore();
                }
            });
            Some((tunnels, forward))
        }
        None => None,
    };
    let profile = agent
        .as_ref()
        .map(|agent| acp_profile(state_root, &agent.id));
    let access = match (&proxy, &tunnels, &profile) {
        (Some(proxy), _, _) => isolation::Access::Proxy {
            port: proxy.port(),
            token: proxy.token(),
        },
        (None, Some((tunnels, _)), Some(profile)) => isolation::Access::OwnSignIn {
            profile,
            port: tunnels.port(),
        },
        _ => return Err(BackendError::WrongBackend),
    };
    // Dropping an unfinished launch tears down whatever it started.
    let mut process = tokio::select! {
        process = isolation::Process::launch(
            backend,
            thread,
            workspace,
            state_root,
            programs,
            access,
        ) => process?,
        _ = cancel.cancelled() => return Err(BackendError::Cancelled),
    };
    if let Some(workspace) = &process.workspace {
        input.insert_str(
            0,
            &format!(
                "Assigned workspace: {}\nUse this directory for project work.\n",
                workspace.display()
            ),
        );
    }
    let result = {
        let operation = async {
            match (thread.backend, agent) {
                (CodingBackend::Codex, _) => {
                    codex::run(&mut process, thread, prompt, &input, &images, progress).await
                }
                (CodingBackend::ClaudeAgent, _) => {
                    claude::run(&mut process, thread, prompt, &input, &images, progress).await
                }
                (CodingBackend::Acp, Some(agent)) => {
                    // The agent keeps its own system prompt; the mode's
                    // prompt and current grant notice lead the transcript instead.
                    let grants =
                        acp_grant_notice(process.workspace.as_deref(), &thread.grant.capabilities);
                    let input = format!("{prompt}\n{grants}{input}");
                    acp::run(
                        &mut process,
                        acp::Session {
                            label: agent.label,
                            meta: None,
                            approve_within: Some(thread.grant.capabilities.clone()),
                            grant_context: Some(acp::GrantContext {
                                mode: thread.mode,
                                project: thread.project.is_some(),
                            }),
                        },
                        &input,
                        &images,
                        progress,
                    )
                    .await
                }
                (CodingBackend::Native | CodingBackend::Acp, _) => Err(BackendError::Native),
            }
        };
        tokio::select! {
            result = tokio::time::timeout(std::time::Duration::from_secs(600), operation) => result.map_err(BackendError::Timeout).and_then(|result| result),
            _ = cancel.cancelled() => Err(BackendError::Cancelled),
        }
    };
    drop(proxy);
    process.stop().await;
    if let Some((tunnels, forward)) = tunnels {
        drop(tunnels);
        // The forwarder only relays activity; once the proxy is gone it
        // ends, and a failure there has no one left to report to.
        forward.await.ignore();
    }
    match result {
        Err(BackendError::Empty {
            backend,
            detail,
            blocked_hosts: _,
        }) => {
            let hosts = blocked_hosts
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_default();
            Err(BackendError::Empty {
                backend,
                detail,
                blocked_hosts: hosts,
            })
        }
        other => other,
    }
}
/// The user message a backend run answers: the latest one.
pub(crate) fn answered(thread: &Thread) -> Option<&Message> {
    thread
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
}
fn transcript(thread: &Thread) -> Result<String> {
    let mut text = String::new();
    for message in &thread.messages {
        if matches!(message.role, Role::User | Role::Assistant) {
            text.push_str(if message.role == Role::User {
                "\nUSER:\n"
            } else {
                "\nASSISTANT:\n"
            });
            text.push_str(&crate::provider::message_content(message));
            check(
                text.len() <= TRANSCRIPT_LIMIT,
                BackendError::TranscriptTooLarge,
            )?;
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_backend(id: &str) -> BackendConfig {
        BackendConfig {
            kind: CodingBackend::Acp,
            executable: "/opt/agent/bin/agent".into(),
            runtime_root: "/opt/agent".into(),
            adapter_script: None,
            program_directories: false,
            agent: Some(AcpAgent {
                id: id.into(),
                label: Id::new_v4().to_string(),
                args: vec![],
                login_program: None,
                login_args: vec![],
                hosts: vec![],
            }),
        }
    }

    #[test]
    fn an_acp_agent_serves_only_its_owner_and_its_own_conversations() {
        let id = "fixture";
        let backends = [agent_backend(id)];
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Code);
        thread.backend = CodingBackend::Acp;
        thread.acp_agent = Some(id.into());
        assert!(validate_acp_selection(&backends, &thread).is_ok());
        thread.acp_agent = Some("other".into());
        assert!(matches!(
            validate_acp_selection(&backends, &thread),
            Err(BackendError::UnknownAgent(_))
        ));
        thread.acp_agent = Some(id.into());
        thread.chat = Some(Box::new(ChatBinding {
            messenger: Id::new_v4().to_string(),
            chat: Id::new_v4().to_string(),
        }));
        assert!(matches!(
            validate_acp_selection(&backends, &thread),
            Err(BackendError::SharedSignIn)
        ));
        thread.chat = None;
        thread.parent = Some(Id::new_v4());
        assert!(matches!(
            validate_acp_selection(&backends, &thread),
            Err(BackendError::Delegation)
        ));
    }

    #[test]
    fn validate_installed_paths_rejects_missing_non_executable_and_misplaced_paths() {
        let dir = tempfile::tempdir().unwrap();
        let state_root = dir.path().join("state");
        let install_root = dir.path().join("install");
        let outside_root = dir.path().join("outside");
        std::fs::create_dir_all(&state_root).unwrap();
        std::fs::create_dir_all(install_root.join("bin")).unwrap();
        std::fs::create_dir_all(&outside_root).unwrap();

        let exe = install_root.join("bin/agy");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        let script = install_root.join("index.js");
        std::fs::write(&script, "console.log('ok');\n").unwrap();
        let outside_exe = outside_root.join("agy");
        std::fs::write(&outside_exe, "#!/bin/sh\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::set_permissions(&outside_exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let make =
            |executable: &Path, runtime_root: &Path, adapter_script: Option<&Path>| BackendConfig {
                kind: CodingBackend::Acp,
                executable: executable.display().to_string(),
                runtime_root: runtime_root.display().to_string(),
                adapter_script: adapter_script.map(|p| p.display().to_string()),
                program_directories: false,
                agent: Some(AcpAgent {
                    id: "antigravity".into(),
                    label: "Antigravity".into(),
                    args: vec!["acp".into()],
                    login_program: None,
                    login_args: vec![],
                    hosts: vec![],
                }),
            };

        // Missing executable is rejected at save time.
        let missing = make(&install_root.join("bin/missing"), &install_root, None);
        assert!(matches!(
            validate_installed_paths(&missing, &state_root),
            Err(BackendError::Missing {
                what: MissingPath::Executable,
                ..
            })
        ));

        // Non-executable file on Unix is rejected.
        #[cfg(unix)]
        {
            let non_exec = make(&exe, &install_root, None);
            assert!(matches!(
                validate_installed_paths(&non_exec, &state_root),
                Err(BackendError::Placement(_))
            ));
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        // Executable outside runtime_root is rejected.
        let outside = make(&outside_exe, &install_root, None);
        assert!(matches!(
            validate_installed_paths(&outside, &state_root),
            Err(BackendError::Placement(_))
        ));

        // runtime_root overlapping state_root is rejected.
        let state_exe = state_root.join("agy");
        std::fs::write(&state_exe, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&state_exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let overlapping = make(&state_exe, &state_root, None);
        assert!(matches!(
            validate_installed_paths(&overlapping, &state_root),
            Err(BackendError::Placement(_))
        ));

        // Missing adapter script is rejected.
        let bad_script = make(&exe, &install_root, Some(&install_root.join("missing.js")));
        assert!(matches!(
            validate_installed_paths(&bad_script, &state_root),
            Err(BackendError::Missing {
                what: MissingPath::AdapterScript,
                ..
            })
        ));

        // Valid executable + script inside runtime_root succeeds.
        let valid = make(&exe, &install_root, Some(&script));
        assert!(validate_installed_paths(&valid, &state_root).is_ok());
    }

    #[test]
    fn empty_backend_error_lists_detail_and_blocked_hosts_when_present() {
        let plain = BackendError::Empty {
            backend: "Antigravity".into(),
            detail: None,
            blocked_hosts: Vec::new(),
        };
        assert_eq!(
            plain.to_string(),
            "Antigravity completed without a text response"
        );

        let detail_only = BackendError::Empty {
            backend: "Antigravity".into(),
            detail: Some("last tool call: read_file (Read, Failed)".into()),
            blocked_hosts: Vec::new(),
        };
        assert_eq!(
            detail_only.to_string(),
            "Antigravity completed without a text response (last tool call: read_file (Read, Failed))"
        );

        let blocked = BackendError::Empty {
            backend: "Antigravity".into(),
            detail: None,
            blocked_hosts: vec![
                "aicode.googleapis.com".into(),
                "businessaicode.googleapis.com".into(),
            ],
        };
        assert_eq!(
            blocked.to_string(),
            "Antigravity completed without a text response \
             (blocked connections to: aicode.googleapis.com, businessaicode.googleapis.com; \
             add needed hosts in Settings → Providers)"
        );

        let both = BackendError::Empty {
            backend: "Antigravity".into(),
            detail: Some("permission refused for write (Edit)".into()),
            blocked_hosts: vec!["play.googleapis.com".into()],
        };
        assert_eq!(
            both.to_string(),
            "Antigravity completed without a text response \
             (permission refused for write (Edit); \
             also blocked connections to: play.googleapis.com)"
        );
    }

    #[test]
    fn acp_grant_notice_reports_workspace_and_granted_vs_ungranted_tools() {
        let none = acp_grant_notice(None, &std::collections::BTreeSet::new());
        assert!(none.contains("No project workspace is attached"), "{none}");
        assert!(
            none.contains("Granted tools for this conversation: none."),
            "{none}"
        );

        let partial = acp_grant_notice(
            Some(Path::new("/work")),
            &[Capability::ReadWorkspace].into(),
        );
        assert!(
            !partial.contains("No project workspace is attached"),
            "{partial}"
        );
        assert!(
            partial.contains("Granted tools for this conversation: read workspace."),
            "{partial}"
        );
        assert!(
            partial.contains("Not granted (permission requests will be rejected): write workspace, execute commands, fetch/network."),
            "{partial}"
        );

        let all = acp_grant_notice(
            Some(Path::new("/work")),
            &[
                Capability::ReadWorkspace,
                Capability::WriteWorkspace,
                Capability::Execute,
                Capability::Network,
            ]
            .into(),
        );
        assert!(!all.contains("Not granted"), "{all}");
    }
}
