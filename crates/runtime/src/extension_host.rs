//! The gateway side of extension execution: policy, the worker process and
//! the host calls it relays.
//!
//! Every invocation runs in a fresh `agent206 extension-worker` child with a
//! cleared environment; on Linux that child is also confined by
//! `a206_sandbox`, with no network, no project files and nothing to execute
//! but itself. The worker holds no authority; each host call it
//! relays is checked here against the call's effective grant, which is the
//! intersection of the user's grant to the extension, the caller's scope and
//! what the tool or panel declares.
use crate::search_tool::WebSearcher;
use crate::store::{StatePut, StateQuota, Store, StoreError};
use a206_core::{
    Capability, ErrorKind, ErrorReport, Id, PluginSource, PluginSummary,
    extension::{
        Args, HookEvent, HookPayload, HookSpec, HookVerdict, ToolOutput, ToolSpec, TriggerOutput,
        UiEvent, View,
    },
};
use a206_extensions::{
    ArgError, Limits, Manifest, ManifestError,
    abi::{
        ABI, Call, GitDiff, HostErrorCode, HostFailure, HostReply, HostRequest, Invocation,
        LogLevel, Outcome, PatchFailure, PatchResult, WebSearchRequest,
    },
    worker::{Frame, Start},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Wall-clock bound on one invocation, host calls included.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Wall-clock bound on one lifecycle hook invocation (INT-027, AUTH-042).
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(3);
/// Resource bounds for one lifecycle hook invocation: tighter fuel, output,
/// and host-call budgets than full tool calls.
pub const HOOK_LIMITS: Limits = Limits {
    module_bytes: 16 * 1024 * 1024,
    memory_bytes: 16 * 1024 * 1024,
    fuel: 10_000_000,
    input_bytes: 256 * 1024,
    output_bytes: 64 * 1024,
    host_calls: 64,
    host_request_bytes: 256 * 1024,
    host_reply_bytes: 256 * 1024,
};
/// Wall-clock bound on one git host call, metadata checks included.
/// Time a web search leaves the guest to format its results.
const SEARCH_RESERVE: Duration = Duration::from_secs(1);
/// Time a download leaves the guest to report what it wrote.
const DOWNLOAD_RESERVE: Duration = Duration::from_secs(1);
/// The bundled extension that searches the web.
pub const WEB_EXTENSION: &str = "agent206.web";
pub const GIT_TIMEOUT: Duration = Duration::from_secs(5);
/// Time a git write keeps in reserve before the invocation's deadline, for
/// the commit and index write after its point of no return and the reply.
pub const GIT_WRITE_RESERVE: Duration = Duration::from_secs(3);
/// Time a lifecycle hook's mutating file/git write keeps in reserve before the
/// invocation's deadline for point-of-no-return completion and reply delivery.
pub const HOOK_WRITE_RESERVE: Duration = Duration::from_secs(1);
/// Largest file a guest may read in one call.
pub const MAX_FILE: u64 = 512 * 1024;
/// Most entries one directory listing returns.
pub const MAX_ENTRIES: usize = 1024;
/// Persisted state per extension.
pub const STATE_QUOTA: StateQuota = StateQuota {
    entries: 64,
    bytes: 256 * 1024,
};
const MAX_KEY: usize = 128;
const MAX_LOGS: u32 = 32;
const MAX_LOG_MESSAGE: usize = 1024;

/// Why an extension call failed.
#[derive(Debug, thiserror::Error)]
pub enum ExtensionError {
    #[error("extension `{0}` is not installed")]
    NotInstalled(String),
    #[error("extension `{0}` is disabled")]
    Disabled(String),
    #[error("the bundled extensions are invalid")]
    Builtins(#[source] ManifestError),
    #[error(transparent)]
    Package(#[from] packages::PackageError),
    #[error("\"{0}\" is bundled with Agent 206; disable it instead")]
    Bundled(String),
    #[error("\"{0}\" was updated as it started; try again")]
    Updated(String),
    #[error("a sealed environment keeps no extension packages: nothing seals their files")]
    Sealed,
    #[error("no prepared extension package has that digest")]
    NotProposed,
    #[error(
        "{} prepared extension packages are already waiting for review; ask the user to install or dismiss one first",
        a206_core::MAX_EXTENSION_PROPOSALS
    )]
    TooManyProposals,
    #[error("\"{0}\" is already installed with exactly this package")]
    AlreadyInstalled(String),
    #[error("could not record the extension")]
    Store(#[from] StoreError),
    #[error("the extension install task failed")]
    Join(#[source] tokio::task::JoinError),
    #[error(transparent)]
    Call(#[from] ArgError),
    #[error("\"{extension}\" needs the \"{}\" permission", capability.label())]
    NotGranted {
        extension: String,
        capability: Capability,
    },
    #[error("this conversation does not allow \"{}\"", capability.label())]
    OutOfScope { capability: Capability },
    #[error("choose a project: this extension works with project files")]
    NoProject,
    #[error("could not read gateway state")]
    Poisoned,
    #[error("could not locate the agent206 executable")]
    CurrentExe(#[source] std::io::Error),
    #[error("could not start the extension worker")]
    Spawn(#[source] std::io::Error),
    #[error("could not confine the extension worker")]
    Confine(#[from] crate::sandbox::ConfineError),
    #[error("the extension worker channel failed")]
    Channel(#[source] std::io::Error),
    #[error("the extension worker sent an invalid frame")]
    Frame(#[source] a206_protocol::Error),
    #[error("the extension worker exited without a result")]
    Exited,
    #[error("extension did not finish within {} seconds", TIMEOUT.as_secs())]
    Timeout(#[source] tokio::time::error::Elapsed),
    /// The worker's engine failed; the report keeps its cause chain.
    #[error("extension failed")]
    Failed(#[source] ErrorReport),
    /// The guest reported a failure. `cause` is the last host call the
    /// gateway itself refused or failed, never the guest's claim about it.
    #[error("{message}")]
    Guest {
        code: String,
        message: String,
        #[source]
        cause: Option<Box<HostCause>>,
    },
    #[error("extension answered with the wrong kind of result")]
    Unexpected,
}
impl crate::error::Classified for ExtensionError {
    fn kind(&self) -> Option<ErrorKind> {
        use crate::error::classify;
        Some(match self {
            Self::NotInstalled(_) => ErrorKind::NotFound,
            Self::Disabled(_) | Self::NotGranted { .. } | Self::OutOfScope { .. } => {
                ErrorKind::PermissionDenied
            }
            Self::NoProject | Self::Bundled(_) => ErrorKind::InvalidRequest,
            Self::Package(error) => return classify(error),
            Self::Store(error) => return classify(error),
            Self::Join(_) => ErrorKind::Internal,
            Self::Updated(_) | Self::TooManyProposals | Self::AlreadyInstalled(_) => {
                ErrorKind::Conflict
            }
            Self::NotProposed => ErrorKind::NotFound,
            Self::Builtins(_) | Self::Poisoned | Self::CurrentExe(_) => ErrorKind::Internal,
            Self::Confine(error) => return classify(error),
            Self::Spawn(_) | Self::Channel(_) | Self::Exited | Self::Sealed => {
                ErrorKind::Unavailable
            }
            Self::Frame(_) | Self::Unexpected => ErrorKind::Protocol,
            Self::Timeout(_) => ErrorKind::Timeout,
            Self::Call(error) => return classify(error),
            Self::Failed(_) | Self::Guest { .. } => return None,
        })
    }
}
/// A host call's failure as the guest heard it, with the gateway's own
/// report of it when it has one (a web search's typed failure, say), so its
/// kind and causes reach the client unchanged.
#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
pub struct HostCause {
    pub failure: HostFailure,
    #[source]
    pub report: Option<ErrorReport>,
}
impl crate::error::Classified for HostCause {
    fn kind(&self) -> Option<ErrorKind> {
        match &self.report {
            Some(report) => Some(report.kind),
            None => crate::error::classify(&self.failure),
        }
    }
}
impl crate::error::Classified for HostFailure {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self.code {
            HostErrorCode::Denied => ErrorKind::PermissionDenied,
            HostErrorCode::NoWorkspace | HostErrorCode::Invalid | HostErrorCode::TooLarge => {
                ErrorKind::InvalidRequest
            }
            HostErrorCode::NotFound => ErrorKind::NotFound,
            HostErrorCode::Budget | HostErrorCode::Exists | HostErrorCode::Conflict => {
                ErrorKind::Conflict
            }
            HostErrorCode::Unsupported | HostErrorCode::Other => return None,
            HostErrorCode::Io => ErrorKind::Storage,
            HostErrorCode::Timeout => ErrorKind::Timeout,
            HostErrorCode::Network => ErrorKind::Unavailable,
        })
    }
}

/// Who is calling and what they may use.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    /// The project root for workspace host calls.
    pub workspace: Option<PathBuf>,
    /// The caller's own ceiling: a thread's effective grant for agent calls,
    /// or `None` for a user acting directly, bounded only by the user's grant
    /// to the extension.
    pub ceiling: Option<BTreeSet<Capability>>,
    /// Reads the caller's ceiling as it stands now, for an invocation that
    /// runs without anyone watching it, such as a scheduled trigger check:
    /// each host call is checked against it as well, so a conversation grant
    /// withdrawn mid-invocation stops the calls that need it.
    pub current: Option<CurrentCeiling>,
    /// The project whose approved skills the skills builtin may read for
    /// this call; `None` for every other caller.
    pub project_skills: Option<crate::skill_tool::ProjectSkills>,
    /// The conversation whose folder grants absolute file paths may reach
    /// (FILE-040); read again for every call, so a revoked grant stops the
    /// next one. `None` for callers that are not a conversation.
    pub folders: Option<Id>,
    /// The agent, conversation and ticket a brokered credential is used for
    /// (AUTH-082), when an agent's conversation calls; `None` for the user.
    pub use_for: Option<a206_broker::UseFor>,
}

/// Reads a caller's current ceiling; `None` once the caller is gone.
#[derive(Clone)]
pub struct CurrentCeiling(Arc<dyn Fn() -> Option<BTreeSet<Capability>> + Send + Sync>);
impl CurrentCeiling {
    pub fn new(read: impl Fn() -> Option<BTreeSet<Capability>> + Send + Sync + 'static) -> Self {
        Self(Arc::new(read))
    }
    fn read(&self) -> Option<BTreeSet<Capability>> {
        (self.0)().map(|mut ceiling| {
            Capability::implied(&mut ceiling);
            ceiling
        })
    }
}
impl std::fmt::Debug for CurrentCeiling {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CurrentCeiling")
    }
}

/// An enabled extension tool, as the run engine offers it to models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionTool {
    pub extension: String,
    pub spec: ToolSpec,
}

/// An enabled extension lifecycle hook whose declared capabilities are granted
/// (INT-027, AUTH-042).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionHook {
    pub extension: String,
    pub spec: HookSpec,
}

/// What [`ExtensionHost::catalog`] reads.
#[derive(Debug, Clone)]
pub struct Catalog {
    pub plugins: Vec<PluginSummary>,
    pub proposals: Vec<a206_core::ExtensionProposal>,
}
/// Capabilities that only make sense inside a project: a call declaring any
/// of them is refused without one.
pub const PROJECT_CAPABILITIES: [Capability; 4] = [
    Capability::ReadWorkspace,
    Capability::WriteWorkspace,
    Capability::GitRead,
    Capability::GitWrite,
];
/// One enabled extension's tools, or why they could not be read.
#[derive(Debug)]
pub struct ExtensionTools {
    pub extension: String,
    pub tools: Result<Vec<ToolSpec>, ExtensionError>,
}

#[derive(Clone)]
pub struct ExtensionHost {
    store: Arc<Mutex<Store>>,
    net: Arc<dyn crate::network::Net>,
    /// Holds installed packages. Passed to unconfined workers; a confined
    /// worker gets an empty one instead.
    data_dir: PathBuf,
    /// Serializes changes to the package store.
    packages: Arc<Mutex<()>>,
    /// Per-extension state lock: tools declaring `side_effects` and panel
    /// events take an exclusive write lock so read-modify-write cycles over
    /// extension KV state cannot interleave and lose updates; read-only calls
    /// take a shared read lock so they run concurrently while never seeing a
    /// half-committed multi-key write.
    state_locks: Arc<Mutex<BTreeMap<String, Arc<tokio::sync::RwLock<()>>>>>,
    /// Answers `agent206.web`'s web searches; set once the gateway that
    /// holds the search settings exists.
    searcher: Arc<std::sync::OnceLock<Arc<dyn WebSearcher>>>,
    /// Manages isolated-profile CDP browser sessions (`INT-082`, `INT-026`).
    browser: Arc<browser::BrowserManager>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateLock {
    Read,
    Write,
}
/// What an update keeps of the grants the user gave the version it replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grants {
    /// The user supplied the new package: keep what its manifest still requests.
    Keep,
    /// An agent prepared it: nothing, so the user reviews every permission again.
    Clear,
}
/// An extension's validated manifest, with its module when it is installed
/// rather than bundled.
struct Loaded {
    manifest: Manifest,
    module: Option<Vec<u8>>,
    /// The recorded source this was loaded from.
    source: PluginSource,
}
impl ExtensionHost {
    pub fn new(store: Arc<Mutex<Store>>, data_dir: PathBuf) -> Self {
        let browser = Arc::new(browser::BrowserManager::new(&data_dir));
        let host = Self {
            store,
            net: Arc::new(crate::network::Internet),
            data_dir,
            packages: Arc::default(),
            state_locks: Arc::default(),
            searcher: Arc::default(),
            browser,
        };
        if let Err(error) = host.prune() {
            // Leftover files only take space; the next start tries again.
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "could not prune extension packages"
            );
        }
        host
    }
    /// Remove package files that no installed extension or proposal records.
    fn prune(&self) -> Result<(), ExtensionError> {
        let _serial = self.packages.lock().map_err(|_| ExtensionError::Poisoned)?;
        let keep = {
            let store = self.store.lock().map_err(|_| ExtensionError::Poisoned)?;
            let installed = store
                .state
                .plugins
                .iter()
                .filter_map(|plugin| match &plugin.source {
                    PluginSource::Installed { digest } => Some(digest.clone()),
                    PluginSource::Bundled => None,
                });
            let proposed = store
                .state
                .extension_proposals
                .iter()
                .map(|proposal| proposal.digest.clone());
            installed.chain(proposed).collect()
        };
        Ok(packages::prune(
            &packages::directory(&self.data_dir),
            &keep,
        )?)
    }

    /// Let `agent206.web` search through `searcher`. Only the first call
    /// counts: the gateway makes it once, as it starts.
    pub(crate) fn set_searcher(&self, searcher: Arc<dyn WebSearcher>) {
        if self.searcher.set(searcher).is_err() {
            tracing::warn!("the web searcher was already set");
        }
    }

    /// The folders `thread` holds now (FILE-040).
    pub(crate) fn folders_of(&self, thread: Id) -> Vec<a206_core::folders::FolderAccess> {
        match self.store.lock() {
            Ok(store) => crate::folders::current(&store.state, thread, crate::provider::now()),
            Err(_) => vec![],
        }
    }

    /// The search services `agent206.web` can use, in the user's order.
    pub(crate) fn search_services(&self) -> Vec<a206_core::web_search::SearchConfig> {
        self.searcher
            .get()
            .map(|searcher| searcher.services())
            .unwrap_or_default()
    }

    /// Tools of enabled extensions whose declared capabilities the user has
    /// granted. A caller still checks its own ceiling with [`Self::call_tool`].
    pub fn tools(&self) -> Result<Vec<ExtensionTool>, ExtensionError> {
        Ok(self
            .plugins()?
            .into_iter()
            // SkillToolHost exposes this builtin under its stable legacy names.
            .filter(|plugin| plugin.enabled && plugin.id != crate::skill_tool::EXTENSION)
            .flat_map(|plugin| {
                let granted = plugin.granted;
                let extension = plugin.id;
                plugin
                    .tools
                    .into_iter()
                    .filter(move |tool| tool.capabilities.is_subset(&granted))
                    .map(move |spec| ExtensionTool {
                        extension: extension.clone(),
                        spec,
                    })
            })
            .collect())
    }

    /// Each enabled extension's tools whose declared capabilities the user
    /// has granted, read from its validated manifest (the declaration
    /// [`Self::call_tool`] checks against). An extension whose manifest cannot
    /// be loaded is reported on its own; the others are still listed.
    pub fn tool_sources(&self) -> Result<Vec<ExtensionTools>, ExtensionError> {
        Ok(self
            .plugins()?
            .into_iter()
            .filter(|plugin| plugin.enabled && plugin.id != crate::skill_tool::EXTENSION)
            .map(|plugin| {
                let tools = self.load(&plugin.id).map(|loaded| {
                    loaded
                        .manifest
                        .tools
                        .into_iter()
                        .filter(|tool| tool.capabilities.is_subset(&plugin.granted))
                        .collect()
                });
                ExtensionTools {
                    extension: plugin.id,
                    tools,
                }
            })
            .collect())
    }

    /// Run a tool. Arguments are checked against its declaration first.
    ///
    /// Dropping the future stops the call: the worker child is killed
    /// (`kill_on_drop`) and nothing of the invocation keeps running except a
    /// bounded workspace read already handed to the blocking pool, whose
    /// result is discarded. Extension state written before the drop stays.
    pub async fn call_tool(
        &self,
        extension: &str,
        tool: &str,
        args: Args,
        scope: Scope,
    ) -> Result<ToolOutput, ExtensionError> {
        let loaded = self.load(extension)?;
        let spec = loaded.manifest.tool(tool)?;
        a206_extensions::check_args(spec, &args)?;
        let call = Call::Tool {
            name: tool.into(),
            args,
        };
        let declared = spec.capabilities.clone();
        let lock_mode = if spec.side_effects {
            StateLock::Write
        } else {
            StateLock::Read
        };
        match self
            .invoke(loaded, &declared, call, scope, lock_mode)
            .await?
        {
            Outcome::Tool(output) => Ok(output),
            _ => Err(ExtensionError::Unexpected),
        }
    }

    /// Render a panel, after `event` if the user pressed one of its elements.
    pub async fn open_panel(
        &self,
        extension: &str,
        panel: &str,
        event: Option<UiEvent>,
        scope: Scope,
    ) -> Result<View, ExtensionError> {
        let loaded = self.load(extension)?;
        let spec = loaded.manifest.panel(panel)?;
        let lock_mode = if event.is_some() {
            StateLock::Write
        } else {
            StateLock::Read
        };
        let call = Call::Panel {
            id: panel.into(),
            event,
        };
        let declared = spec.capabilities.clone();
        match self
            .invoke(loaded, &declared, call, scope, lock_mode)
            .await?
        {
            Outcome::Panel(view) => Ok(view),
            _ => Err(ExtensionError::Unexpected),
        }
    }

    /// Check `args` against trigger `trigger` of `extension`, as installed now.
    pub fn trigger_args(
        &self,
        extension: &str,
        trigger: &str,
        args: &Args,
    ) -> Result<(), ExtensionError> {
        let loaded = self.load(extension)?;
        Ok(a206_extensions::check_args(
            loaded.manifest.trigger(trigger)?,
            args,
        )?)
    }

    /// Ask whether trigger `trigger` fired for the scheduled job `job`, given
    /// the `cursor` its previous check kept. Arguments are checked against
    /// its declaration first. Dropping the future stops the check, as with
    /// [`Self::call_tool`].
    pub async fn check_trigger(
        &self,
        extension: &str,
        trigger: &str,
        job: Id,
        args: Args,
        cursor: Option<serde_bytes::ByteBuf>,
        scope: Scope,
    ) -> Result<TriggerOutput, ExtensionError> {
        let loaded = self.load(extension)?;
        let spec = loaded.manifest.trigger(trigger)?;
        a206_extensions::check_args(spec, &args)?;
        let call = Call::Trigger {
            name: trigger.into(),
            job: job.to_string(),
            args,
            cursor,
        };
        let declared = spec.capabilities.clone();
        let lock_mode = if spec.side_effects {
            StateLock::Write
        } else {
            StateLock::Read
        };
        match self
            .invoke(loaded, &declared, call, scope, lock_mode)
            .await?
        {
            Outcome::Trigger(output) => Ok(output),
            _ => Err(ExtensionError::Unexpected),
        }
    }

    /// Enabled extensions' hooks for `event` (matching `tool`, when given)
    /// whose declared capabilities the user granted and `scope` permits
    /// (INT-027, AUTH-042). Disabled extensions and ungranted hooks are never
    /// returned.
    pub fn hooks_for(
        &self,
        event: HookEvent,
        tool: Option<&str>,
        scope: &Scope,
    ) -> Result<Vec<ExtensionHook>, ExtensionError> {
        let mut ceiling = scope.ceiling.as_ref().map(|caps| {
            let mut expanded = caps.clone();
            Capability::implied(&mut expanded);
            expanded
        });
        if let Some(current) = &scope.current {
            let live = current.read().unwrap_or_default();
            ceiling = Some(match ceiling {
                Some(mut prev) => {
                    prev.retain(|c| live.contains(c));
                    prev
                }
                None => live,
            });
        }
        let by_folders = match scope.folders {
            Some(thread) => {
                let store = self.store.lock().map_err(|_| ExtensionError::Poisoned)?;
                crate::tools::folder_capabilities(&crate::folders::current(
                    &store.state,
                    thread,
                    crate::provider::now(),
                ))
            }
            None => BTreeSet::new(),
        };
        let mut hooks = Vec::new();
        for plugin in self.plugins()? {
            if !plugin.enabled {
                continue;
            }
            for spec in plugin.hooks {
                if spec.event != event {
                    continue;
                }
                if let Some(tool_name) = tool
                    && !spec.matches_tool(tool_name)
                {
                    continue;
                }
                if !spec.capabilities.is_subset(&plugin.granted) {
                    continue;
                }
                let files_only = crate::tools::folder_tool(&spec.capabilities);
                let allowed_by_ceiling = ceiling.as_ref().is_none_or(|c| {
                    spec.capabilities
                        .iter()
                        .all(|cap| c.contains(cap) || (files_only && by_folders.contains(cap)))
                });
                if !allowed_by_ceiling {
                    continue;
                }
                if scope.workspace.is_none()
                    && !(files_only && !by_folders.is_empty())
                    && PROJECT_CAPABILITIES
                        .iter()
                        .any(|c| spec.capabilities.contains(c))
                {
                    continue;
                }
                hooks.push(ExtensionHook {
                    extension: plugin.id.clone(),
                    spec,
                });
            }
        }
        Ok(hooks)
    }

    /// Run one declared lifecycle hook with bounded hook fuel and timeout
    /// (INT-027, AUTH-042). Re-verifies manifest, enabled state, grants, and
    /// package digest before spawning the confined worker.
    pub async fn call_hook(
        &self,
        extension: &str,
        hook: &str,
        event: HookEvent,
        payload: HookPayload,
        scope: Scope,
    ) -> Result<HookVerdict, ExtensionError> {
        self.call_hook_until(extension, hook, event, payload, scope, None)
            .await
    }

    /// As [`Self::call_hook`], but the invocation also ends at the caller's
    /// absolute `until` deadline when that is earlier than [`HOOK_TIMEOUT`].
    /// Host calls compute their budgets, including a mutating write's
    /// reserve, from the earlier of the two, so a write never starts when the
    /// caller would give up on the hook before its reply is delivered.
    pub async fn call_hook_until(
        &self,
        extension: &str,
        hook: &str,
        event: HookEvent,
        payload: HookPayload,
        scope: Scope,
        until: Option<tokio::time::Instant>,
    ) -> Result<HookVerdict, ExtensionError> {
        let loaded = self.load(extension)?;
        let spec = loaded.manifest.hook(hook)?;
        if spec.event != event {
            return Err(ExtensionError::Unexpected);
        }
        let call = Call::Hook {
            name: hook.into(),
            event,
            payload,
        };
        let declared = spec.capabilities.clone();
        match self
            .invoke_with_bounds(
                loaded,
                &declared,
                call,
                scope,
                StateLock::Write,
                HOOK_LIMITS,
                HOOK_TIMEOUT,
                until,
                HOOK_WRITE_RESERVE,
            )
            .await?
        {
            Outcome::Hook(verdict) => {
                verdict.validate().map_err(|_| ExtensionError::Unexpected)?;
                Ok(verdict)
            }
            _ => Err(ExtensionError::Unexpected),
        }
    }

    /// Every installed extension and every package waiting for review, as
    /// the user sees them on the Extensions page.
    pub fn catalog(&self) -> Result<Catalog, ExtensionError> {
        let store = self.store.lock().map_err(|_| ExtensionError::Poisoned)?;
        Ok(Catalog {
            plugins: store.state.plugins.clone(),
            proposals: store.state.extension_proposals.clone(),
        })
    }
    fn plugins(&self) -> Result<Vec<PluginSummary>, ExtensionError> {
        Ok(self
            .store
            .lock()
            .map_err(|_| ExtensionError::Poisoned)?
            .state
            .plugins
            .clone())
    }
    /// The manifest and module recorded for `extension`. An installed
    /// package is verified against its digest on every load.
    fn load(&self, extension: &str) -> Result<Loaded, ExtensionError> {
        let not_installed = || ExtensionError::NotInstalled(extension.into());
        let plugin = self
            .plugins()?
            .into_iter()
            .find(|p| p.id == extension)
            .ok_or_else(not_installed)?;
        match plugin.source {
            PluginSource::Bundled => a206_extensions::builtin(extension)
                .map_err(ExtensionError::Builtins)?
                .map(|builtin| Loaded {
                    manifest: builtin.manifest,
                    module: None,
                    source: PluginSource::Bundled,
                })
                .ok_or_else(not_installed),
            PluginSource::Installed { digest } => {
                let package =
                    packages::load(&packages::directory(&self.data_dir), extension, &digest)?;
                Ok(Loaded {
                    manifest: package.manifest,
                    module: Some(package.module),
                    source: PluginSource::Installed { digest },
                })
            }
        }
    }

    /// Install or update a third-party package (user operation). It arrives
    /// disabled; an update keeps only the grants its new manifest requests.
    /// Installing the package already installed changes nothing, apart from
    /// restoring its stored copy if that was altered.
    pub async fn install(
        &self,
        manifest: String,
        module: Vec<u8>,
    ) -> Result<PluginSummary, ExtensionError> {
        let package = packages::prepare(manifest, module)?;
        let host = self.clone();
        tokio::task::spawn_blocking(move || host.install_blocking(package))
            .await
            .map_err(ExtensionError::Join)?
    }
    fn install_blocking(
        &self,
        package: packages::Package,
    ) -> Result<PluginSummary, ExtensionError> {
        let _serial = self.packages.lock().map_err(|_| ExtensionError::Poisoned)?;
        self.install_locked(package, Grants::Keep)
    }
    /// Store and record `package`, withdrawing any proposal of the same
    /// package. The caller holds the package lock.
    fn install_locked(
        &self,
        package: packages::Package,
        grants: Grants,
    ) -> Result<PluginSummary, ExtensionError> {
        let dir = packages::directory(&self.data_dir);
        let created = packages::store(&dir, &package)?;
        // A package directory this install created is removed again if the
        // install is not recorded; nothing else refers to it.
        let discard = |error: ExtensionError| {
            if created && let Err(cleanup) = packages::remove(&dir, &package.digest) {
                tracing::warn!(error = &cleanup as &dyn std::error::Error, extension = %package.manifest.id, "could not remove an unrecorded extension package");
            }
            error
        };
        let id = package.manifest.id.clone();
        let mut store = self
            .store
            .lock()
            .map_err(|_| discard(ExtensionError::Poisoned))?;
        let plugins = &mut store.state.plugins;
        let previous = plugins.iter().position(|p| p.id == id);
        let installed = PluginSource::Installed {
            digest: package.digest.clone(),
        };
        let granted = match previous.map(|index| &plugins[index]) {
            // Unreachable while bundled ids keep the reserved prefix.
            Some(plugin) if plugin.source == PluginSource::Bundled => {
                return Err(discard(ExtensionError::Bundled(id)));
            }
            // The same package again: nothing the user reviewed changed.
            Some(plugin) if plugin.source == installed => return Ok(plugin.clone()),
            Some(plugin) if grants == Grants::Keep => plugin.granted.clone(),
            Some(_) | None => BTreeSet::new(),
        };
        let mut summary = package.manifest.summary(false, &granted);
        summary.source = installed;
        let replaced = match previous {
            Some(index) => Some(std::mem::replace(&mut plugins[index], summary.clone())),
            None => {
                plugins.push(summary.clone());
                None
            }
        };
        // The files now belong to the installed extension.
        store
            .state
            .extension_proposals
            .retain(|proposal| proposal.digest != package.digest);
        // A refused persist restores the earlier state.
        store
            .persist(Some(a206_core::EventKind::ExtensionChanged {
                id: id.clone(),
            }))
            .map_err(|error| discard(error.into()))?;
        drop(store);
        if let Some(PluginSource::Installed { digest }) = replaced.map(|p| p.source)
            && let Err(error) = packages::remove(&dir, &digest)
        {
            // The new package is recorded; the leftover copy is pruned at the
            // next start.
            tracing::warn!(error = &error as &dyn std::error::Error, extension = %id, "could not remove the replaced extension package");
        }
        Ok(summary)
    }

    /// Remove an installed extension, its stored state and its package.
    pub async fn uninstall(&self, extension: String) -> Result<(), ExtensionError> {
        let host = self.clone();
        tokio::task::spawn_blocking(move || host.uninstall_blocking(&extension))
            .await
            .map_err(ExtensionError::Join)?
    }
    fn uninstall_blocking(&self, extension: &str) -> Result<(), ExtensionError> {
        let _serial = self.packages.lock().map_err(|_| ExtensionError::Poisoned)?;
        let mut store = self.store.lock().map_err(|_| ExtensionError::Poisoned)?;
        let index = store
            .state
            .plugins
            .iter()
            .position(|p| p.id == extension)
            .ok_or_else(|| ExtensionError::NotInstalled(extension.into()))?;
        let PluginSource::Installed { digest } = store.state.plugins[index].source.clone() else {
            return Err(ExtensionError::Bundled(extension.into()));
        };
        // State first: if recording the removal then fails, the extension is
        // still listed and uninstalling again finishes the job.
        store.clear_extension_state(extension)?;
        store.state.plugins.remove(index);
        store.persist(Some(a206_core::EventKind::ExtensionChanged {
            id: extension.into(),
        }))?;
        drop(store);
        if let Ok(mut locks) = self.state_locks.lock() {
            locks.remove(extension);
        }
        // On failure the files are no longer recorded and are pruned at the
        // next start; the error says so.
        packages::remove(&packages::directory(&self.data_dir), &digest)?;
        Ok(())
    }

    fn state_lock(&self, extension: &str) -> Result<Arc<tokio::sync::RwLock<()>>, ExtensionError> {
        let mut locks = self
            .state_locks
            .lock()
            .map_err(|_| ExtensionError::Poisoned)?;
        Ok(Arc::clone(
            locks
                .entry(extension.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::RwLock::new(()))),
        ))
    }

    async fn invoke(
        &self,
        loaded: Loaded,
        declared: &BTreeSet<Capability>,
        call: Call,
        scope: Scope,
        lock_mode: StateLock,
    ) -> Result<Outcome, ExtensionError> {
        self.invoke_with_bounds(
            loaded,
            declared,
            call,
            scope,
            lock_mode,
            Limits::default(),
            TIMEOUT,
            None,
            GIT_WRITE_RESERVE,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn invoke_with_bounds(
        &self,
        loaded: Loaded,
        declared: &BTreeSet<Capability>,
        call: Call,
        mut scope: Scope,
        lock_mode: StateLock,
        limits: Limits,
        timeout: Duration,
        until: Option<tokio::time::Instant>,
        write_reserve: Duration,
    ) -> Result<Outcome, ExtensionError> {
        if let Some(ceiling) = &mut scope.ceiling {
            Capability::implied(ceiling);
        }
        if let Some(current) = &scope.current {
            let live = current.read().unwrap_or_default();
            scope.ceiling = Some(match scope.ceiling.take() {
                Some(mut prev) => {
                    prev.retain(|c| live.contains(c));
                    prev
                }
                None => live,
            });
        }
        let Loaded {
            manifest,
            module,
            source,
        } = loaded;
        let plugin = self
            .plugins()?
            .into_iter()
            .find(|p| p.id == manifest.id)
            .ok_or_else(|| ExtensionError::NotInstalled(manifest.id.clone()))?;
        if plugin.source != source {
            return Err(ExtensionError::Updated(manifest.name.clone()));
        }
        if !plugin.enabled {
            return Err(ExtensionError::Disabled(manifest.id.clone()));
        }
        // A file tool may run without the project's capabilities when the
        // conversation holds folders: its calls then reach only those
        // folders, checked path by path (FILE-040).
        let files_only = crate::tools::folder_tool(declared);
        let by_folders = match scope.folders {
            Some(thread) if files_only => {
                let store = self.store.lock().map_err(|_| ExtensionError::Poisoned)?;
                crate::tools::folder_capabilities(&crate::folders::current(
                    &store.state,
                    thread,
                    crate::provider::now(),
                ))
            }
            _ => BTreeSet::new(),
        };
        for capability in declared {
            if !plugin.granted.contains(capability) {
                return Err(ExtensionError::NotGranted {
                    extension: manifest.name.clone(),
                    capability: *capability,
                });
            }
            if scope
                .ceiling
                .as_ref()
                .is_some_and(|c| !c.contains(capability))
                && !by_folders.contains(capability)
            {
                return Err(ExtensionError::OutOfScope {
                    capability: *capability,
                });
            }
        }
        if scope.workspace.is_none()
            && by_folders.is_empty()
            && PROJECT_CAPABILITIES.iter().any(|c| declared.contains(c))
        {
            return Err(ExtensionError::NoProject);
        }
        // What the call may use on the project itself: only what the
        // caller's own ceiling allows, never what folders added.
        let effective = match &scope.ceiling {
            Some(ceiling) => declared.intersection(ceiling).copied().collect(),
            None => declared.clone(),
        };
        let deadline = bounded_deadline(tokio::time::Instant::now(), timeout, until);
        if deadline <= tokio::time::Instant::now()
            && let Err(elapsed) =
                tokio::time::timeout_at(deadline, std::future::pending::<()>()).await
        {
            return Err(ExtensionError::Timeout(elapsed));
        }
        let host = HostCalls {
            extension: manifest.id.clone(),
            effective,
            declared: declared.clone(),
            current: scope.current,
            workspace: scope.workspace,
            folders: scope.folders,
            folder: None,
            skills_root: self.data_dir.join("skills"),
            project_skills: scope.project_skills,
            store: Arc::clone(&self.store),
            hosts: manifest.hosts.clone(),
            net: Arc::clone(&self.net),
            searcher: self.searcher.get().cloned(),
            browser: Arc::clone(&self.browser),
            use_for: scope.use_for,
            user_git: git_commit::UserGit::load,
            deadline,
            write_reserve,
            source,
            logs: 0,
            last_failure: None,
            last_report: None,
            pending_report: None,
        };
        let start = Start {
            extension: manifest.id.clone(),
            module: module.map(serde_bytes::ByteBuf::from),
            invocation: Invocation { abi: ABI, call },
            limits,
        };
        let state_lock = self.state_lock(&manifest.id)?;
        tokio::time::timeout_at(deadline, async move {
            let _read;
            let _write;
            match lock_mode {
                StateLock::Read => _read = state_lock.read().await,
                StateLock::Write => _write = state_lock.write().await,
            }
            self.run_worker(start, host).await
        })
        .await
        .map_err(ExtensionError::Timeout)?
    }

    /// Not cancel-safe in the sense of preserving progress: dropping the
    /// future kills the worker (`kill_on_drop`), abandoning the invocation.
    async fn run_worker(
        &self,
        start: Start,
        mut host: HostCalls,
    ) -> Result<Outcome, ExtensionError> {
        let mut worker = self.spawn_worker().await?;
        let child = worker.child();
        let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(ExtensionError::Exited);
        };
        let exchange = async {
            write_frame(&mut input, &start).await?;
            loop {
                match read_frame::<Frame>(&mut output).await? {
                    Frame::Host(request) => {
                        let reply = host.handle(request).await;
                        write_frame(&mut input, &reply).await?;
                    }
                    Frame::Done(result) => break Ok(result),
                }
            }
        };
        let result = match exchange.await {
            Ok(result) => result,
            // A worker that never answered may never have started.
            Err(error @ (ExtensionError::Exited | ExtensionError::Channel(_))) => {
                return Err(match worker.startup_failure().await {
                    Some(start) => crate::sandbox::ConfineError::Start(start).into(),
                    None => error,
                });
            }
            Err(error) => return Err(error),
        };
        let child = worker.child();
        // The worker exits after its result; reap it rather than leave a zombie.
        drop(input);
        if let Err(error) = child.wait().await {
            tracing::warn!(error = &error as &dyn std::error::Error, extension = %start.extension, "could not reap the extension worker");
        }
        worker.stop().await;
        match result.map_err(ExtensionError::Failed)? {
            Outcome::Failed(guest) => Err(ExtensionError::Guest {
                code: guest.code,
                message: guest.message,
                cause: host.last_failure.map(|failure| {
                    Box::new(HostCause {
                        failure,
                        report: host.last_report,
                    })
                }),
            }),
            outcome => Ok(outcome),
        }
    }
}

/// A running worker, confined on Linux and macOS.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Worker(crate::sandbox::Confined);
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct Worker(tokio::process::Child);
impl Worker {
    fn child(&mut self) -> &mut tokio::process::Child {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return &mut self.0.child;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return &mut self.0;
    }
    async fn stop(self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.0.stop().await;
    }
    /// Why the sandbox kept the worker from starting, if it did.
    async fn startup_failure(&mut self) -> Option<crate::sandbox::StartError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return self.0.startup_failure().await;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return None;
    }
}

impl ExtensionHost {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    async fn spawn_worker(&self) -> Result<Worker, ExtensionError> {
        let child = tokio::process::Command::new(
            std::env::current_exe().map_err(ExtensionError::CurrentExe)?,
        )
        .arg("--data-dir")
        .arg(&self.data_dir)
        .arg("extension-worker")
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(ExtensionError::Spawn)?;
        Ok(Worker(child))
    }

    /// A missing sandbox layer is an error, never an unconfined worker.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn spawn_worker(&self) -> Result<Worker, ExtensionError> {
        // The worker keeps nothing; its data directory is the empty scratch.
        let confined = crate::sandbox::Confined::spawn_self(|scratch| {
            vec![
                "--data-dir".into(),
                scratch.into(),
                "extension-worker".into(),
            ]
        })
        .await?;
        Ok(Worker(confined))
    }
}

async fn write_frame<T: serde::Serialize>(
    writer: &mut (impl AsyncWriteExt + Unpin),
    value: &T,
) -> Result<(), ExtensionError> {
    let frame = a206_protocol::encode(value).map_err(ExtensionError::Frame)?;
    writer
        .write_all(&frame)
        .await
        .map_err(ExtensionError::Channel)?;
    writer.flush().await.map_err(ExtensionError::Channel)
}
async fn read_frame<T: serde::de::DeserializeOwned>(
    reader: &mut (impl AsyncReadExt + Unpin),
) -> Result<T, ExtensionError> {
    let eof = |error: std::io::Error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            ExtensionError::Exited
        } else {
            ExtensionError::Channel(error)
        }
    };
    let mut header = [0; a206_protocol::HEADER];
    reader.read_exact(&mut header).await.map_err(eof)?;
    let len = a206_protocol::payload_size(&header).map_err(ExtensionError::Frame)?;
    let mut payload = vec![0; len];
    reader.read_exact(&mut payload).await.map_err(eof)?;
    a206_protocol::decode_payload(&payload).map_err(ExtensionError::Frame)
}

/// Executes relayed host calls for one invocation.
struct HostCalls {
    skills_root: PathBuf,
    /// The project skills the caller may read, if any.
    project_skills: Option<crate::skill_tool::ProjectSkills>,
    extension: String,
    effective: BTreeSet<Capability>,
    /// What the invoked tool declares: a call in a granted folder may use
    /// no more, whatever the folder allows.
    declared: BTreeSet<Capability>,
    /// The caller's current ceiling, read again for every call.
    current: Option<CurrentCeiling>,
    workspace: Option<PathBuf>,
    /// The conversation whose folder grants absolute paths may reach.
    folders: Option<Id>,
    /// The granted folder the call being executed is confined to.
    folder: Option<PathBuf>,
    store: Arc<Mutex<Store>>,
    /// The manifest's network destinations.
    hosts: Vec<String>,
    net: Arc<dyn crate::network::Net>,
    /// Answers web searches, for the bundled `agent206.web` only.
    searcher: Option<Arc<dyn WebSearcher>>,
    /// Gateway-owned isolated browser session manager (`INT-082`, `INT-026`).
    browser: Arc<browser::BrowserManager>,
    /// Whom a brokered credential is used for (AUTH-082).
    use_for: Option<a206_broker::UseFor>,
    /// Reads the user's own git settings for a commit.
    user_git: fn() -> Result<git_commit::UserGit, HostFailure>,
    /// When the whole invocation times out and its pending replies are lost.
    deadline: tokio::time::Instant,
    /// Time kept before `deadline` for a mutating write's point of no return
    /// and its reply to reach the guest.
    write_reserve: Duration,
    /// The package this invocation runs; calls stop once it is replaced.
    source: PluginSource,
    logs: u32,
    last_failure: Option<HostFailure>,
    /// The gateway's report of `last_failure`, when it has one.
    last_report: Option<ErrorReport>,
    /// The report of the host call being executed, if it failed with one.
    pending_report: Option<ErrorReport>,
}
/// When an invocation that starts at `start` and may run for `timeout` must
/// end: the earlier of that and the caller's own absolute deadline.
fn bounded_deadline(
    start: tokio::time::Instant,
    timeout: Duration,
    until: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    let own = start + timeout;
    until.map_or(own, |until| until.min(own))
}
fn failure(code: HostErrorCode, message: &str) -> HostFailure {
    HostFailure {
        code,
        message: message.into(),
    }
}
impl HostCalls {
    /// How long a call with a point of no return may run before it must
    /// stop, leaving room for its outcome to reach the guest.
    fn write_budget(&self) -> Result<Duration, HostFailure> {
        let budget = self
            .deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .saturating_sub(self.write_reserve)
            .min(GIT_TIMEOUT);
        if budget.is_zero() {
            return Err(failure(
                HostErrorCode::Budget,
                "too little time is left in this call to change files",
            ));
        }
        Ok(budget)
    }
    async fn handle(&mut self, mut request: HostRequest) -> HostReply {
        let routed = match self.route(&mut request) {
            Ok(routed) => routed,
            Err(failure) => {
                self.last_failure = Some(failure.clone());
                self.last_report = None;
                return HostReply::Failed(failure);
            }
        };
        self.folder = routed.folder;
        self.pending_report = None;
        let result = self.execute(request).await;
        self.folder = None;
        match result {
            Ok(mut reply) => {
                if let Some(shown) = &routed.shown {
                    folders::show(&mut reply, shown);
                }
                // A patch reports a file's failure inside its reply, which
                // the guest turns into its own failure: keep the cause.
                if let HostReply::Patched(PatchResult {
                    failed: Some(PatchFailure { failure, .. }),
                    ..
                }) = &reply
                {
                    self.last_failure = Some(failure.clone());
                    self.last_report = None;
                }
                reply
            }
            Err(failure) => {
                self.last_failure = Some(failure.clone());
                self.last_report = self.pending_report.take();
                HostReply::Failed(failure)
            }
        }
    }
    async fn skill_reply(
        &self,
        name: &str,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Result<HostReply, HostFailure> {
        // Only the bundled module itself, never a package installed under any id.
        if self.extension != crate::skill_tool::EXTENSION || self.source != PluginSource::Bundled {
            return Err(failure(
                HostErrorCode::Denied,
                "skill reads are restricted to the skills builtin",
            ));
        }
        // Project skills are read only while the conversation may still
        // read its project, so a grant revoked during the call withdraws
        // them; profile skills stay readable.
        let project = self
            .project_skills
            .as_ref()
            .filter(|_| self.may_read_project());
        let sources = |settings: &a206_core::Settings| {
            let project = project.filter(|p| {
                crate::gateway::trust::is_root_trusted(&settings.trusted_workspaces, &p.root)
            });
            crate::skill_tool::Sources::new(settings, &self.skills_root, project)
        };
        let pins = sources(&self.lock()?.state.settings);
        // The index reaches project files only when a project skill is
        // approved; a named read reaches them only for a `project:` name.
        let reads_project = match name {
            crate::skill_tool::LIST => pins.has_approved_project_skills(),
            crate::skill_tool::INFO => {
                project.is_some()
                    && arguments
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|skill| skill.starts_with(crate::skill_tool::PROJECT_PREFIX))
            }
            _ => false,
        };
        let approved = pins.clone();
        let request = crate::tools::ToolRequest {
            call: String::new(),
            name: name.into(),
            arguments,
            approved: false,
        };
        let text = crate::skill_tool::io(move || crate::skill_tool::read(&approved, &request))
            .await
            .map_err(|error| {
                let report = crate::error::handle("skill_host_read", &error);
                let code = if matches!(&error, crate::skill_tool::SkillToolError::TooLarge { .. }) {
                    HostErrorCode::TooLarge
                } else {
                    match report.kind {
                        ErrorKind::PermissionDenied => HostErrorCode::Denied,
                        ErrorKind::NotFound => HostErrorCode::NotFound,
                        ErrorKind::InvalidRequest => HostErrorCode::Invalid,
                        ErrorKind::Timeout => HostErrorCode::Timeout,
                        _ => HostErrorCode::Io,
                    }
                };
                failure(code, &report.message)
            })?;
        // Read outside the store lock: the caller's ceiling takes it.
        if reads_project && !self.may_read_project() {
            return Err(failure(
                HostErrorCode::Denied,
                "the conversation this runs for no longer allows reading its project",
            ));
        }
        let store = self.lock()?;
        if sources(&store.state.settings) != pins
            || !store
                .state
                .plugins
                .iter()
                .any(|p| p.id == self.extension && p.enabled)
        {
            return Err(failure(
                HostErrorCode::Denied,
                "skill approval or extension permission changed during the read",
            ));
        }
        Ok(HostReply::File(text.into_bytes().into()))
    }
    /// Search through the user's search services, whose keys the vault
    /// broker spends. Only the bundled web extension may, as only the
    /// skills builtin reads skills: no installed package spends them.
    async fn web_search(&mut self, request: WebSearchRequest) -> Result<HostReply, HostFailure> {
        if self.extension != WEB_EXTENSION || self.source != PluginSource::Bundled {
            return Err(failure(
                HostErrorCode::Denied,
                "web searches are restricted to the bundled web extension",
            ));
        }
        let Some(searcher) = &self.searcher else {
            return Err(failure(
                HostErrorCode::Unsupported,
                "this gateway does not search the web",
            ));
        };
        // Leave the guest time to read the results before the invocation ends.
        let budget = self
            .deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .saturating_sub(SEARCH_RESERVE);
        match tokio::time::timeout(budget, searcher.search(request, self.use_for.clone())).await {
            Ok(Ok(results)) => Ok(HostReply::WebResults(results)),
            Ok(Err(error)) => {
                let report = crate::error::handle("web_search", &error);
                let code = match report.kind {
                    ErrorKind::InvalidRequest => HostErrorCode::Invalid,
                    ErrorKind::NotFound => HostErrorCode::NotFound,
                    ErrorKind::PermissionDenied => HostErrorCode::Denied,
                    ErrorKind::Unavailable | ErrorKind::Provider => HostErrorCode::Network,
                    _ => HostErrorCode::Other,
                };
                let refused = failure(code, &report.message);
                // The client hears the search's own kind and causes.
                self.pending_report = Some(report);
                Err(refused)
            }
            Err(_) => Err(failure(HostErrorCode::Timeout, "the search timed out")),
        }
    }
    /// Whether a download may still be published where it was routed, asked
    /// again at its point of no return: a transfer can outlive a revoked
    /// folder grant, extension grant or conversation ceiling.
    fn download_permit(&self) -> download::Permit {
        let store = Arc::clone(&self.store);
        let (extension, source) = (self.extension.clone(), self.source.clone());
        let (folder, folders) = (self.folder.clone(), self.folders);
        let current = self.current.clone();
        Box::new(move || {
            let needed = [Capability::Web, Capability::WriteWorkspace];
            {
                let Ok(store) = store.lock() else {
                    return false;
                };
                let granted = store.state.plugins.iter().any(|p| {
                    p.id == extension
                        && p.source == source
                        && p.enabled
                        && needed.iter().all(|c| p.granted.contains(c))
                });
                let in_folder = match (&folder, folders) {
                    (None, _) => true,
                    (Some(folder), Some(thread)) => {
                        crate::folders::current(&store.state, thread, crate::provider::now())
                            .iter()
                            .any(|held| held.write && folder.starts_with(&held.path))
                    }
                    (Some(_), None) => false,
                };
                if !granted || !in_folder {
                    return false;
                }
            }
            // Read outside the store lock: the caller's ceiling may take it.
            match &current {
                None => true,
                Some(current) => current.read().is_some_and(|ceiling| {
                    ceiling.contains(&Capability::Web)
                        && (folder.is_some() || ceiling.contains(&Capability::WriteWorkspace))
                }),
            }
        })
    }
    /// Where a file call goes: the project, or a granted folder.
    fn route(&self, request: &mut HostRequest) -> Result<folders::Routed, HostFailure> {
        let write =
            a206_extensions::required_capabilities(request).contains(&Capability::WriteWorkspace);
        let home = crate::folders::home();
        let held = || match self.folders {
            Some(thread) => match self.store.lock() {
                Ok(store) => crate::folders::current(&store.state, thread, crate::provider::now()),
                Err(_) => vec![],
            },
            None => vec![],
        };
        folders::route(
            request,
            write,
            self.workspace.as_deref(),
            home.as_deref(),
            held,
        )
    }
    /// Whether the caller's conversation may read its project now.
    fn may_read_project(&self) -> bool {
        self.current
            .as_ref()
            .and_then(CurrentCeiling::read)
            .is_some_and(|ceiling| crate::instructions::permitted(&ceiling))
    }
    async fn execute(&mut self, request: HostRequest) -> Result<HostReply, HostFailure> {
        // The stored plugin is read again for every call, so disabling or
        // revoking takes effect inside an invocation already running.
        let required = a206_extensions::required_capabilities(&request);
        let denied = {
            let store = self.lock()?;
            match store
                .state
                .plugins
                .iter()
                .find(|p| p.id == self.extension && p.source == self.source && p.enabled)
            {
                None => Some("this extension is not enabled".to_owned()),
                // In a granted folder, routing already found the grant
                // under the store lock; the user's grant to the extension
                // and the invoked tool's own declaration still apply.
                // Web is never a folder's to give: it stays checked
                // against the caller's own ceiling.
                Some(plugin) => required
                    .iter()
                    .find(|c| {
                        let allowed = match self.folder {
                            Some(_) if file_capability(c) => self.declared.contains(c),
                            _ => self.effective.contains(c),
                        };
                        !(plugin.granted.contains(c) && allowed)
                    })
                    .map(|missing| format!("this call is not granted \"{}\"", missing.label())),
            }
        };
        if let Some(message) = denied {
            return Err(failure(HostErrorCode::Denied, &message));
        }
        // Read outside the store lock: the caller's ceiling may take it.
        let from_ceiling: Vec<Capability> = required
            .iter()
            .filter(|c| self.folder.is_none() || !file_capability(c))
            .copied()
            .collect();
        // In a folder only what the folder can't give is checked here.
        let checked = self.folder.is_none() || !from_ceiling.is_empty();
        if let Some(current) = self.current.as_ref().filter(|_| checked) {
            let message = match current.read() {
                None => Some("the conversation this runs for is gone".to_owned()),
                Some(ceiling) => {
                    from_ceiling
                        .iter()
                        .find(|c| !ceiling.contains(c))
                        .map(|missing| {
                            format!(
                                "the conversation this runs for no longer allows \"{}\"",
                                missing.label()
                            )
                        })
                }
            };
            if let Some(message) = message {
                return Err(failure(HostErrorCode::Denied, &message));
            }
        }
        match request {
            HostRequest::SkillList => {
                self.skill_reply(crate::skill_tool::LIST, serde_json::Map::new())
                    .await
            }
            HostRequest::SkillRead { name, path } => {
                let mut args = serde_json::Map::new();
                args.insert("name".into(), serde_json::Value::String(name));
                if let Some(path) = path {
                    args.insert("path".into(), serde_json::Value::String(path));
                }
                self.skill_reply(crate::skill_tool::INFO, args).await
            }
            HostRequest::ReadFile { path } => {
                let root = self.root()?;
                blocking(move || workspace::read_file(root, &path)).await
            }
            HostRequest::ListDirectory { path } => {
                let root = self.root()?;
                blocking(move || workspace::list_directory(root, &path)).await
            }
            HostRequest::Search {
                path,
                query,
                max_matches,
            } => {
                let root = self.root()?;
                blocking(move || workspace::search(root, &path, &query, max_matches)).await
            }
            HostRequest::SearchPattern {
                path,
                pattern,
                regex,
                ignore_case,
                include,
                max_matches,
                include_ignored,
            } => {
                let root = self.root()?;
                blocking(move || {
                    let options = workspace::Pattern {
                        regex,
                        ignore_case,
                        include: include.as_deref(),
                        include_ignored,
                    };
                    workspace::search_pattern(root, &path, &pattern, options, max_matches)
                })
                .await
            }
            HostRequest::Find {
                path,
                glob,
                max_results,
                include_ignored,
            } => {
                let root = self.root()?;
                blocking(move || workspace::find(root, &path, &glob, include_ignored, max_results))
                    .await
            }
            HostRequest::WriteFile {
                path,
                contents,
                overwrite,
            } => {
                let root = self.root()?;
                blocking(move || workspace::write_file(root, &path, &contents, overwrite)).await
            }
            HostRequest::EditFile { path, old, new } => {
                let root = self.root()?;
                blocking(move || workspace::edit_file(root, &path, &old, &new)).await
            }
            HostRequest::PatchFiles { files, check_only } => {
                let root = self.root()?;
                if check_only {
                    // Check-only patches write nothing and have no point of no
                    // return, so they do not require the mutating write reserve.
                    let budget = self
                        .deadline
                        .saturating_duration_since(tokio::time::Instant::now())
                        .min(GIT_TIMEOUT);
                    if budget.is_zero() {
                        return Err(failure(
                            HostErrorCode::Budget,
                            "too little time is left in this call to check the patch",
                        ));
                    }
                    git_call_with_timeout(
                        move |interrupt| workspace::patch_files(root, &files, true, &interrupt),
                        budget,
                    )
                    .await
                } else {
                    // As for a commit: a patch that has started putting files in
                    // place finishes and is reported, so it must start early
                    // enough to reach the guest before the invocation ends.
                    let budget = self.write_budget()?;
                    git_write_call_with_timeout(
                        move |interrupt| workspace::patch_files(root, &files, false, &interrupt),
                        budget,
                    )
                    .await
                }
            }
            HostRequest::CreateDirectory { path } => {
                let root = self.root()?;
                blocking(move || workspace::create_directory(root, &path)).await
            }
            HostRequest::StatPath { path } => {
                let root = self.root()?;
                blocking(move || workspace::stat_path(root, &path)).await
            }
            HostRequest::DiskSpace { path } => {
                let root = self.root()?;
                blocking(move || workspace::disk_space(root, &path)).await
            }
            HostRequest::MovePath {
                from,
                to,
                overwrite,
            } => {
                let root = self.root()?;
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| workspace::move_path(root, &from, &to, overwrite, &interrupt),
                    budget,
                )
                .await
            }
            HostRequest::CopyPath {
                from,
                to,
                overwrite,
            } => {
                let root = self.root()?;
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| workspace::copy_path(root, &from, &to, overwrite, &interrupt),
                    budget,
                )
                .await
            }
            HostRequest::DeletePath { path, recursive } => {
                let root = self.root()?;
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| workspace::delete_path(root, &path, recursive, &interrupt),
                    budget,
                )
                .await
            }
            HostRequest::GitStatus => {
                let root = self.workspace()?;
                git_call(move |interrupt| git::status(root, interrupt)).await
            }
            HostRequest::GitLog { max } => {
                let root = self.workspace()?;
                git_call(move |interrupt| git::log(root, max, &interrupt)).await
            }
            HostRequest::GitBranches => {
                let root = self.workspace()?;
                git_call(move |interrupt| git_branch::list(root, &interrupt)).await
            }
            HostRequest::GitCreateBranch { name, start } => {
                let root = self.workspace()?;
                let user = self.user_git;
                // As for a commit: a branch made at the last moment still
                // reaches the guest.
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| {
                        git_branch::create(root, &name, start.as_deref(), user, &interrupt)
                    },
                    budget,
                )
                .await
            }
            HostRequest::GitTags => {
                let root = self.workspace()?;
                git_call(move |interrupt| git_tag::list(root, &interrupt)).await
            }
            HostRequest::GitCreateTag {
                name,
                target,
                message,
            } => {
                let root = self.workspace()?;
                let user = self.user_git;
                // As for a commit: a tag made at the last moment still
                // reaches the guest.
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| {
                        git_tag::create(
                            root,
                            &name,
                            target.as_deref(),
                            message.as_deref(),
                            user,
                            &interrupt,
                        )
                    },
                    budget,
                )
                .await
            }
            HostRequest::GitSwitchBranch { name } => {
                let root = self.workspace()?;
                let user = self.user_git;
                // A switch that has started changing files finishes and is
                // reported, so it must start early enough to reach the guest.
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| git_switch::switch(root, &name, user, interrupt),
                    budget,
                )
                .await
            }
            HostRequest::GitDiff { path, staged } => {
                let root = self.workspace()?;
                git_call(move |interrupt| {
                    let compared = git::Compared {
                        path: &path,
                        from: None,
                        staged,
                    };
                    git::diff(root, &compared, &interrupt)
                })
                .await
            }
            HostRequest::GitCommit { message, paths } => {
                let root = self.workspace()?;
                let user = self.user_git;
                // Stop early enough that a commit made at the last moment
                // still reaches the guest before the invocation is dropped.
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| {
                        let selection = git_commit::Selection::Paths(&paths);
                        git_commit::commit(root, &message, selection, &user()?, &interrupt)
                    },
                    budget,
                )
                .await
            }
            HostRequest::GitCommitStaged { message } => {
                let root = self.workspace()?;
                let user = self.user_git;
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| {
                        let selection = git_commit::Selection::Staged;
                        git_commit::commit(root, &message, selection, &user()?, &interrupt)
                    },
                    budget,
                )
                .await
            }
            HostRequest::GitStage { paths, unstage } => {
                let root = self.workspace()?;
                let user = self.user_git;
                // As for a commit: an index written at the last moment
                // still reaches the guest before the invocation is dropped.
                let budget = self.write_budget()?;
                git_write_call_with_timeout(
                    move |interrupt| git_stage::stage(root, &paths, unstage, user, &interrupt),
                    budget,
                )
                .await
            }
            HostRequest::Fetch { url } => fetch::fetch(self.net.as_ref(), &self.hosts, &url).await,
            // `web` reaches any public host; the guard still checks each.
            HostRequest::WebFetch { url } => {
                fetch::fetch(
                    self.net.as_ref(),
                    &[a206_extensions::ANY_HOST.to_owned()],
                    &url,
                )
                .await
            }
            HostRequest::WebSearch(request) => self.web_search(request).await,
            HostRequest::WebDownload {
                url,
                path,
                overwrite,
            } => {
                let root = self.root()?;
                // Leave the guest time to report what was written.
                let deadline = self.deadline - DOWNLOAD_RESERVE;
                let permit = self.download_permit();
                download::download(
                    self.net.as_ref(),
                    root,
                    &url,
                    path,
                    overwrite,
                    deadline,
                    permit,
                )
                .await
            }
            HostRequest::StateGet { key } => {
                check_key(&key)?;
                let value = self
                    .lock()?
                    .extension_state(&self.extension, &key)
                    .map_err(|e| state_failure(&e))?;
                Ok(HostReply::State(value.map(Into::into)))
            }
            HostRequest::StatePut { key, value } => {
                check_key(&key)?;
                let put = self
                    .lock()?
                    .put_extension_state(
                        &self.extension,
                        &key,
                        value.as_deref().map(|v| v.as_slice()),
                        STATE_QUOTA,
                    )
                    .map_err(|e| state_failure(&e))?;
                match put {
                    StatePut::Stored => Ok(HostReply::Done),
                    StatePut::Quota => Err(failure(
                        HostErrorCode::Budget,
                        "extension state quota is full",
                    )),
                }
            }
            HostRequest::Log { level, message } => {
                self.logs += 1;
                if self.logs > MAX_LOGS {
                    return Err(failure(HostErrorCode::Budget, "log budget is spent"));
                }
                let message = bounded(&message, MAX_LOG_MESSAGE);
                let extension = self.extension.as_str();
                match level {
                    LogLevel::Debug => tracing::debug!(extension, message, "extension log"),
                    LogLevel::Info => tracing::info!(extension, message, "extension log"),
                    LogLevel::Warn => tracing::warn!(extension, message, "extension log"),
                }
                Ok(HostReply::Done)
            }
            HostRequest::Browser(request) => {
                self.browser
                    .handle(request, Arc::clone(&self.net), self.use_for.as_ref())
                    .await
            }
        }
    }
    /// Where a file call opens its files: a granted folder, opened without
    /// following symbolic links (FILE-041), or the project.
    fn root(&self) -> Result<workspace::Root, HostFailure> {
        match &self.folder {
            Some(folder) => Ok(workspace::Root::folder(folder.clone())),
            None => self.workspace().map(workspace::Root::from),
        }
    }
    fn workspace(&self) -> Result<PathBuf, HostFailure> {
        self.folder
            .clone()
            .or_else(|| self.workspace.clone())
            .ok_or_else(|| {
                failure(
                    HostErrorCode::NoWorkspace,
                    "this conversation has no project: give an absolute path in a folder granted to it, or ask for one with `request_folder_access`",
                )
            })
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Store>, HostFailure> {
        self.store
            .lock()
            .map_err(|_| failure(HostErrorCode::Io, "extension state is unavailable"))
    }
}

/// What a granted folder may stand in for (FILE-040).
fn file_capability(capability: &Capability) -> bool {
    matches!(
        capability,
        Capability::ReadWorkspace | Capability::WriteWorkspace
    )
}

/// A store failure is the gateway's problem, not the guest's: record it here,
/// where it is handled, and give the guest only a generic code.
fn state_failure(error: &StoreError) -> HostFailure {
    crate::error::handle("extension_state", error);
    failure(HostErrorCode::Io, "extension state is unavailable")
}
fn check_key(key: &str) -> Result<(), HostFailure> {
    let valid = (1..=MAX_KEY).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if valid {
        Ok(())
    } else {
        Err(failure(HostErrorCode::Invalid, "invalid state key"))
    }
}
fn bounded(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

async fn blocking(
    work: impl FnOnce() -> Result<HostReply, HostFailure> + Send + 'static,
) -> Result<HostReply, HostFailure> {
    joined_reply(tokio::task::spawn_blocking(work).await)
}
fn joined_reply(
    joined: Result<Result<HostReply, HostFailure>, tokio::task::JoinError>,
) -> Result<HostReply, HostFailure> {
    joined.unwrap_or_else(|error| {
        crate::error::handle("extension_host_call", &error);
        Err(failure(HostErrorCode::Io, "host call failed"))
    })
}
/// Run a blocking git call that stops at `GIT_TIMEOUT` or when this future
/// is dropped (the invocation timed out or was revoked). A blocking task
/// cannot be aborted, so the interrupt flag is how it learns to end; on
/// timeout the flag is raised and the call awaited until it returns.
async fn git_call(
    work: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) -> Result<HostReply, HostFailure>
    + Send
    + 'static,
) -> Result<HostReply, HostFailure> {
    git_call_with_timeout(work, GIT_TIMEOUT).await
}
/// What Git says of the project at `root`, in the words
/// `a206_core::files::GitStatus` reads, whatever the user's own settings are.
pub(crate) async fn git_status(root: PathBuf) -> Result<String, crate::process::ProcessError> {
    let output = crate::process::output(
        tokio::process::Command::new("git")
            .args(["--no-pager", "--no-optional-locks"])
            .args(["-c", "core.fsmonitor=false"])
            .args(["-c", "color.status=false"])
            .args(["-c", "status.relativePaths=true"])
            .args(["status", "--short", "--branch", "--ahead-behind"])
            // A project within a repository has only its own files.
            .args(["--", "."])
            .env("LC_ALL", "C")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .current_dir(root),
        512 * 1024,
        Duration::from_secs(15),
    )
    .await?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}
/// How the file `path` of the project at `root` differs from what it was when
/// it was called `from`, for the user: see [`HostRequest::GitDiff`]. It
/// covers every repository [`git_status`] does.
pub(crate) async fn diff(
    root: PathBuf,
    path: String,
    from: Option<String>,
    staged: bool,
) -> Result<GitDiff, HostFailure> {
    let compare = move |interrupt: Arc<std::sync::atomic::AtomicBool>| {
        let compared = git::Compared {
            path: &path,
            from: from.as_deref(),
            staged,
        };
        git::diff_as_git(root, &compared, &interrupt)
    };
    match git_call(compare).await? {
        HostReply::Diff(diff) => Ok(diff),
        _ => Err(failure(
            HostErrorCode::Io,
            "the repository could not be read",
        )),
    }
}
async fn git_call_with_timeout(
    work: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) -> Result<HostReply, HostFailure>
    + Send
    + 'static,
    timeout: Duration,
) -> Result<HostReply, HostFailure> {
    run_git(work, timeout, Late::Refuse).await
}
/// Like [`git_call`], for a call that changes the workspace or repository
/// (a commit or a patch), stopping at
/// `timeout`. Once past its point of no return it finishes, and its outcome
/// is reported as it is: a commit made after the deadline is still a commit.
/// If this future is dropped, a call that has not reached that point stops
/// without changing anything.
async fn git_write_call_with_timeout(
    work: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) -> Result<HostReply, HostFailure>
    + Send
    + 'static,
    timeout: Duration,
) -> Result<HostReply, HostFailure> {
    run_git(work, timeout, Late::Report).await
}
/// What a git call that returns after its deadline reports.
#[derive(Clone, Copy)]
enum Late {
    /// A read: the deadline has expired, whatever the result.
    Refuse,
    /// A write: its own outcome, which says whether it changed anything.
    Report,
}
async fn run_git(
    work: impl FnOnce(Arc<std::sync::atomic::AtomicBool>) -> Result<HostReply, HostFailure>
    + Send
    + 'static,
    timeout: Duration,
    late: Late,
) -> Result<HostReply, HostFailure> {
    let interrupt = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = Interrupt(Arc::clone(&interrupt));
    let mut call = tokio::task::spawn_blocking(move || work(interrupt));
    match tokio::time::timeout(timeout, &mut call).await {
        Ok(joined) => joined_reply(joined),
        Err(_) => {
            stop.set();
            let completed = joined_reply(call.await);
            match late {
                Late::Report => completed,
                // Joined for cleanup and diagnostics, but a late success
                // cannot undo the deadline that has already expired.
                Late::Refuse => Err(failure(HostErrorCode::Budget, "the git call took too long")),
            }
        }
    }
}
/// Raises a scan's interrupt flag when set or dropped.
pub(crate) struct Interrupt(pub(crate) Arc<std::sync::atomic::AtomicBool>);
impl Interrupt {
    fn set(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}
impl Drop for Interrupt {
    fn drop(&mut self) {
        self.set();
    }
}
pub(crate) mod browser;
mod download;
mod fetch;
mod folders;
mod git;
mod git_branch;
mod git_commit;
pub(crate) mod git_fetch;
pub(crate) mod git_push;
mod git_stage;
mod git_switch;
mod git_tag;
pub mod packages;
mod patch;
mod proposals;
mod workspace;
pub(crate) use workspace::{entries, read_entry, read_limited, walk_attached};

#[cfg(test)]
mod tests;
