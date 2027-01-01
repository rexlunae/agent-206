//! Renderer-independent state, authority and command contracts.
#![forbid(unsafe_code)]
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub mod agents;
pub mod app;
pub mod audit;
pub mod browse;
pub mod doctor;
pub mod error;
pub mod extension;
pub mod files;
pub mod find;
pub mod folders;
pub mod graphs;
pub mod helpers;
pub mod ignore;
pub mod imports;
pub mod joshua;
pub mod journal;
pub mod lines;
pub mod migration;
pub mod operations;
pub mod others;
pub mod peers;
pub mod profiles;
pub mod prompts;
pub mod scheduled;
pub mod search;
pub mod slash;
pub mod ssh_host;
pub mod teams;
pub mod threads;
pub mod tickets;
pub mod tools;
pub mod triggers;
pub mod trust;
pub mod waiting;
pub mod watchers;
pub mod web_search;
pub mod words;
pub use agents::{
    Agent, AgentDraft, AgentModel, AgentSummary, Agents, Function, PersonalityProposal, Staffing,
};
pub use audit::{AuditBuilder, AuditField, AuditFinding, AuditLocation, AuditReport, AuditRule};
pub use error::{ErrorKind, ErrorReport};
pub use ignore::Ignore;
pub use joshua::{
    DEFAULT_JOSHUA_EXPERT_PLACEMENT, DEFAULT_JOSHUA_MODELS_DIR, DEFAULT_JOSHUA_N_CTX,
    DEFAULT_JOSHUA_PORT, DEFAULT_JOSHUA_PREFILL_CHUNK, GgufModelEntry, GgufSplitInfo, HubGgufFile,
    HubModelSummary, JOSHUA_BUILDS_DIR, JoshuaApi, JoshuaBackend, JoshuaChoice, JoshuaExposed,
    JoshuaExposure, JoshuaExposureError, JoshuaExposureTls, JoshuaFeature, JoshuaFlag, JoshuaHost,
    JoshuaHostBackends, JoshuaInstanceConfig, JoshuaInstanceState, JoshuaModelInfo,
    JoshuaOptionCatalog, JoshuaOptionSpec, JoshuaRunState, JoshuaServeOptions, JoshuaValueKind,
    MANAGED_JOSHUA_FLAGS, MAX_DEPLOY_LOG_LINES, MIN_JOSHUA_PORT, ModelSource, OpenFaceMirror,
    UnknownJoshuaBackend, group_gguf_files, is_companion_gguf_path, is_local_companion_gguf_path,
    joshua_build_at, parse_gguf_split,
};
pub use operations::{
    Goal, GoalDraft, GoalStatus, WorkAssignee, WorkItem, WorkItemDraft, WorkPriority, WorkStatus,
};
pub use profiles::{AgentProfile, AgentProfileDraft, AgentProfiles, ProfileProblem, ThreadProfile};
pub use prompts::{AnswerError, PromptAnswer, PromptOutcome, UserPrompt};
pub use search::{MessageHit, SearchError};
pub use teams::{AgentTeam, AgentTeamDraft, AgentTeams, TeamMember, TeamRole, ThreadTeam};
pub use threads::{
    Clearable, DEFAULT_THREAD_LIST_LIMIT, MAX_THREAD_GROUP_LEN, MAX_THREAD_LIST_LIMIT,
    MAX_THREAD_TAG_LEN, MAX_THREAD_TAGS, MAX_THREAD_TITLE_LEN, ThreadAnnotationError,
    ThreadAnnotations, ThreadListFilter, ThreadPage, ThreadSummary,
};
pub use tickets::{
    AgentQueue, Ticket, TicketChange, TicketDraft, TicketHistory, TicketPage, TicketQuery,
    TicketTrail, TicketView,
};
pub use tools::{
    ApprovalDecision, ApprovalMode, ApprovalOutcome, ApprovalRequest, HookNote, OutputCount,
    OutputReduction, ToolBudget, ToolCall, ToolCallState, ToolList, ToolOffer, ToolPermission,
    UnavailableTools,
};
pub use trust::WorkspaceTrustRecord;

pub type Id = Uuid;

/// Compile-time build identifier of this executable (`version+commit[-dirty-hash]`).
/// Compared against [`GatewayInfo::build`] to detect an outdated running gateway.
pub const BUILD_ID: &str = env!("A206_BUILD_ID");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ReadWorkspace,
    WriteWorkspace,
    Execute,
    /// Everything [`Self::Web`] allows, and network access for the
    /// commands and servers the conversation runs. Holding it implies
    /// holding [`Self::Web`].
    Network,
    /// Search the web and read public pages through the gateway's guarded
    /// fetcher (D-24): only public HTTPS destinations, every address and
    /// redirect checked. Unlike [`Self::Network`], it gives commands and
    /// servers no network.
    Web,
    GitRead,
    GitWrite,
    ReviewPullRequests,
    Download,
    Browser,
    UseSecret,
    /// Lend, revoke and (later) create and change vault credentials
    /// (AUTH-090). Held by managers, never by specialists such as coders.
    ManageCredentials,
    SpawnAgent,
    ReadHarness,
    /// Change the settings that shape only the user's own view of the app
    /// (docs/spec/app.md, APP-010); never one that governs the vault or
    /// what agents may do.
    ChangeSettings,
}
impl Capability {
    /// A tool using it can change something outside the conversation: files,
    /// processes, repositories, reviews, downloads, browser state, the use
    /// of a credential or new subagents. Reading capabilities do not.
    pub fn changes_things(self) -> bool {
        match self {
            Self::WriteWorkspace
            | Self::Execute
            | Self::GitWrite
            | Self::ReviewPullRequests
            | Self::Download
            | Self::Browser
            | Self::UseSecret
            | Self::ManageCredentials
            | Self::SpawnAgent
            | Self::ChangeSettings => true,
            Self::ReadWorkspace | Self::Network | Self::Web | Self::GitRead | Self::ReadHarness => {
                false
            }
        }
    }
    /// It acts on one project: its files, commands, repository or pull
    /// requests. Only these are granted per project, on an agent's staffing
    /// there; the others act beyond any one project and are granted on the
    /// agent itself (AGT-011, AGT-030).
    pub fn toward_project(self) -> bool {
        match self {
            Self::ReadWorkspace
            | Self::WriteWorkspace
            | Self::Execute
            | Self::GitRead
            | Self::GitWrite
            | Self::ReviewPullRequests => true,
            Self::Network
            | Self::Web
            | Self::Download
            | Self::Browser
            | Self::UseSecret
            | Self::ManageCredentials
            | Self::SpawnAgent
            | Self::ReadHarness
            | Self::ChangeSettings => false,
        }
    }
    /// Grant or withdraw `self` in `capabilities`, preserving read/write
    /// dependency invariants: enabling write adds its required read, and
    /// disabling read removes what depends on it.
    pub fn toggle_in(self, capabilities: &mut BTreeSet<Self>, allowed: bool) {
        if allowed {
            capabilities.insert(self);
            match self {
                Self::WriteWorkspace => {
                    capabilities.insert(Self::ReadWorkspace);
                }
                Self::GitWrite => {
                    capabilities.insert(Self::GitRead);
                }
                Self::Network => {
                    capabilities.insert(Self::Web);
                }
                _ => {}
            }
        } else {
            capabilities.remove(&self);
            match self {
                Self::ReadWorkspace => {
                    capabilities.remove(&Self::WriteWorkspace);
                    capabilities.remove(&Self::Execute);
                }
                Self::GitRead => {
                    capabilities.remove(&Self::GitWrite);
                }
                Self::Web => {
                    capabilities.remove(&Self::Network);
                }
                _ => {}
            }
        }
    }
    /// Add what the capabilities held imply: [`Self::Network`] implies
    /// [`Self::Web`]. Grants saved before Web existed gain it this way, so
    /// nothing that could read the web before stops being able to.
    pub fn implied(capabilities: &mut BTreeSet<Self>) {
        if capabilities.contains(&Self::Network) {
            capabilities.insert(Self::Web);
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadWorkspace => "Read project files",
            Self::WriteWorkspace => "Edit project files",
            Self::Execute => "Run project commands",
            Self::Network => "Use the network",
            Self::Web => "Search and read the web",
            Self::GitRead => "Read git history",
            Self::GitWrite => {
                "Commit, branch, push and fetch in git, and open and merge pull requests"
            }
            Self::ReviewPullRequests => "Review pull requests",
            Self::Download => "Download files",
            Self::Browser => "Use the browser",
            Self::UseSecret => "Use vault credentials",
            Self::ManageCredentials => "Lend and manage vault credentials",
            Self::SpawnAgent => "Start helpers",
            Self::ReadHarness => "See the app’s own state",
            Self::ChangeSettings => "Change appearance, pins and the default model",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Chat,
    Plan,
    Code,
    Review,
    Research,
    /// Business work outside code (D-10); only an agent's conversation runs
    /// in it.
    Operate,
    /// Following work through a team (AGT-010); only an agent's
    /// conversation runs in it.
    Manage,
}
impl Mode {
    /// The modes a conversation without an agent may choose. Operate and
    /// Manage are agent functions only ([`Self::agent_only`]).
    pub const ALL: [Self; 5] = [
        Self::Chat,
        Self::Plan,
        Self::Code,
        Self::Review,
        Self::Research,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Plan => "Plan",
            Self::Code => "Code",
            Self::Review => "Review",
            Self::Research => "Research",
            Self::Operate => "Operate",
            Self::Manage => "Manage",
        }
    }
    /// Whether only an agent's conversation (or a helper under one) may run
    /// in this mode: it is an agent function no plain conversation chooses.
    pub fn agent_only(self) -> bool {
        matches!(self, Self::Operate | Self::Manage)
    }
    pub fn ceiling(self) -> BTreeSet<Capability> {
        use Capability::*;
        // Every function may start helpers (RUN-058): a helper never holds
        // more than its parent, so the capability widens no authority.
        let grants: &[Capability] = match self {
            Self::Chat => &[ReadHarness, Web, SpawnAgent, ChangeSettings],
            Self::Plan => &[ReadHarness, ReadWorkspace, GitRead, Web, SpawnAgent],
            Self::Code => &[
                ReadHarness,
                ReadWorkspace,
                WriteWorkspace,
                Execute,
                GitRead,
                GitWrite,
                Web,
                Download,
                Browser,
                SpawnAgent,
            ],
            Self::Review => &[
                ReadHarness,
                ReadWorkspace,
                GitRead,
                ReviewPullRequests,
                Web,
                SpawnAgent,
            ],
            Self::Research => &[
                ReadHarness,
                ReadWorkspace,
                Network,
                Web,
                Download,
                Browser,
                SpawnAgent,
            ],
            Self::Operate => &[
                ReadHarness,
                ReadWorkspace,
                WriteWorkspace,
                Network,
                Web,
                Download,
                Browser,
                UseSecret,
                SpawnAgent,
                ChangeSettings,
            ],
            Self::Manage => &[
                ReadHarness,
                ReadWorkspace,
                GitRead,
                Web,
                SpawnAgent,
                ManageCredentials,
                ChangeSettings,
            ],
        };
        grants.iter().copied().collect()
    }
    /// Reasonable out-of-the-box capabilities granted to new user conversations in this mode.
    ///
    /// Always a subset of [`Self::ceiling`]. Mutating/execution tools still default to
    /// [`ToolPermission::Ask`] so the user approves each change or command unless they
    /// configure otherwise. Never includes secret or credential-management capabilities.
    pub fn default_capabilities(self) -> BTreeSet<Capability> {
        use Capability::*;
        let grants: &[Capability] = match self {
            Self::Chat => &[ReadHarness, Web],
            Self::Plan => &[ReadHarness, ReadWorkspace, GitRead, Web],
            Self::Code => &[
                ReadHarness,
                ReadWorkspace,
                WriteWorkspace,
                Execute,
                GitRead,
                GitWrite,
                Web,
                Download,
            ],
            Self::Review => &[ReadHarness, ReadWorkspace, GitRead, Web],
            Self::Research => &[ReadHarness, ReadWorkspace, Network, Web],
            // An agent's conversation takes its grant from its staffing.
            Self::Operate | Self::Manage => &[ReadHarness],
        };
        grants.iter().copied().collect()
    }
    pub fn default_prompt(self) -> &'static str {
        match self {
            Self::Chat => {
                "Help the user clearly. Ask before taking actions outside this conversation."
            }
            Self::Plan => {
                "Inspect available context and prepare a concrete plan. Do not modify the workspace."
            }
            Self::Code => {
                "Implement the assigned task in small, reviewable changes. Verify behavior and report limitations."
            }
            Self::Review => {
                "Review changes for correctness and security. Report actionable findings with evidence. Do not modify files."
            }
            Self::Research => {
                "Research the assigned question, cite primary sources, and distinguish evidence from inference."
            }
            Self::Operate => {
                "Carry out the assigned business work with the documents, services and credentials you are given. Ask before anything that cannot be undone."
            }
            Self::Manage => {
                "Follow the assigned work through your team: split it into tickets, hand them to the agents you route to, review what comes back and report progress."
            }
        }
    }
}

/// A grant has no wildcard semantics. Delegation can only remove capabilities/models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Grant {
    pub capabilities: BTreeSet<Capability>,
    pub models: BTreeSet<ModelKey>,
}
impl Grant {
    pub fn attenuate(&self, mode: Mode, requested: &Self, manifest: &BTreeSet<Capability>) -> Self {
        let ceiling = mode.ceiling();
        Self {
            capabilities: self
                .capabilities
                .intersection(&requested.capabilities)
                .filter(|c| ceiling.contains(c) && manifest.contains(c))
                .copied()
                .collect(),
            models: self
                .models
                .intersection(&requested.models)
                .cloned()
                .collect(),
        }
    }
    pub fn require(&self, capability: Capability) -> Result<(), PolicyError> {
        if self.capabilities.contains(&capability) {
            Ok(())
        } else {
            Err(PolicyError::Denied(capability))
        }
    }
}
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("permission denied: {0:?}")]
    Denied(Capability),
    #[error("model is not allowed for this thread")]
    ModelDenied,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ModelKey {
    pub provider: Id,
    pub model: String,
}

pub mod acp_agents;
pub mod messengers;
pub mod providers;
pub use acp_agents::{
    ACP_AGENT_PRESETS, AcpAgent, AcpAgentError, AcpAgentPreset, BackendLoginPhase,
    BackendLoginState, DetectedCodingAgent, LoginInput,
};
pub use messengers::{
    Admission, ChatBinding, MessengerConfig, MessengerKind, MessengerState, MessengerStatus,
    RefusedChat, WebhookFormat,
};
pub mod mcp;
pub mod schedule;
pub use mcp::{
    McpHttp, McpPromptArgumentInfo, McpPromptInfo, McpResourceInfo, McpServerConfig,
    McpServerState, McpServerStatus, McpToolInfo, ToolPolicy,
};
pub use providers::{ProviderApi, ProviderPreset, ProviderPresetList};
pub use schedule::{
    Delivery, Job, JobAuthor, JobKind, JobOutcome, JobRun, Schedule, ScheduleInputError,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodingBackend {
    #[default]
    Native,
    Codex,
    ClaudeAgent,
    /// An ACP agent the user installed and signed in to themselves; which
    /// one is the thread's `acp_agent`.
    Acp,
}
impl CodingBackend {
    pub const ALL: [Self; 4] = [Self::Native, Self::Codex, Self::ClaudeAgent, Self::Acp];
    pub fn label(self) -> &'static str {
        match self {
            Self::Native => "Agent 206",
            Self::Codex => "Codex",
            Self::ClaudeAgent => "Claude Agent",
            Self::Acp => "ACP agent",
        }
    }
    /// What the user can grant a conversation on this backend, in display
    /// order. Agent 206 enforces git and network grants in its own tools; an
    /// external runtime is confined only by project access and commands, so
    /// it is never offered a grant it could not be held to.
    pub fn grantable(self) -> &'static [Capability] {
        use Capability::*;
        match self {
            Self::Native => &[
                ReadWorkspace,
                WriteWorkspace,
                Execute,
                GitRead,
                GitWrite,
                Network,
                Web,
            ],
            // An ACP agent reaches only its vendor's hosts, through a
            // tunnel proxy, whatever it is granted.
            Self::Codex | Self::ClaudeAgent | Self::Acp => {
                &[ReadWorkspace, WriteWorkspace, Execute]
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendConfig {
    pub kind: CodingBackend,
    /// Absolute executable path: Codex binary, or Node for the Claude ACP adapter.
    pub executable: String,
    /// Installation directory whose code the isolated runtime may read.
    pub runtime_root: String,
    /// Absolute Claude ACP adapter JavaScript entry point; absent for Codex.
    pub adapter_script: Option<String>,
    /// Give the runtime the settings' program directories, read-only and
    /// executable, when its thread is granted Execute. Off unless chosen.
    #[serde(default)]
    pub program_directories: bool,
    /// The ACP agent this configuration launches; set exactly when `kind`
    /// is [`CodingBackend::Acp`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AcpAgent>,
}
impl BackendConfig {
    /// Whether this is the configuration a thread on `backend` (and, for
    /// ACP, on agent `agent`) runs with.
    pub fn serves(&self, backend: CodingBackend, agent: Option<&str>) -> bool {
        self.kind == backend
            && (backend != CodingBackend::Acp
                || self.agent.as_ref().map(|a| a.id.as_str()) == agent)
    }
}

/// Configured accounts are separate from bundled connector identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: Id,
    pub label: String,
    pub base_url: String,
    pub credential: Option<String>,
    #[serde(default)]
    pub api: ProviderApi,
    /// In a sealed environment: a main profile provider, called through
    /// the main vault and not secured by the environment (ENV-017, ENV-018).
    /// The gateway sets it; one it is sent is ignored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub key: ModelKey,
    pub name: String,
    pub context_limit: Option<u64>,
    #[serde(default)]
    pub output_limit: Option<u64>,
    pub input_cost_per_token: Option<f64>,
    pub output_cost_per_token: Option<f64>,
    pub reasoning: Option<bool>,
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    /// The API takes the effort as a `reasoning: {effort}` object
    /// (OpenRouter's catalog describes reasoning that way) rather than as a
    /// top-level `reasoning_effort` (OpenAI and most compatible servers).
    #[serde(default)]
    pub reasoning_object: bool,
    /// Whether the models API reports that the model accepts images;
    /// `None` when it does not say.
    #[serde(default)]
    pub image_input: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    pub provider: Id,
    pub source: String,
    pub fetched_at: u64,
    pub expires_at: u64,
    pub models: Vec<ModelInfo>,
    pub balance: Option<f64>,
    pub balance_currency: Option<String>,
    #[serde(default)]
    pub token_balance: Option<u64>,
}
impl Catalog {
    pub fn stale(&self, now: u64) -> bool {
        now >= self.expires_at
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModePrompt {
    pub mode: Mode,
    pub prompt: String,
    /// Optional user override for capabilities granted to new conversations in this mode.
    /// `None` uses [`Mode::default_capabilities`]; any set is clamped to [`Mode::ceiling`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_capabilities: Option<BTreeSet<Capability>>,
}
impl ModePrompt {
    /// Effective default capabilities for new conversations in this mode, clamped to its ceiling.
    pub fn effective_capabilities(&self) -> BTreeSet<Capability> {
        let ceiling = self.mode.ceiling();
        match &self.default_capabilities {
            Some(custom) => {
                let mut custom = custom.clone();
                Capability::implied(&mut custom);
                custom.intersection(&ceiling).copied().collect()
            }
            None => self
                .mode
                .default_capabilities()
                .intersection(&ceiling)
                .copied()
                .collect(),
        }
    }
}
/// How `git_push` signs in to one forge. Pushes to repositories on `origin`
/// send the vault credential named `credential`, a token, as the password of
/// HTTP Basic authentication with `username`, which the forge prescribes
/// (for example `x-access-token`, `oauth2` or the account name). The vault
/// broker attaches the token, and only if the credential is bound to
/// `origin`; the gateway never reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCredential {
    /// `https://host[:port]` or `ssh://host:port`, as the vault binds
    /// credentials.
    pub origin: String,
    /// Sent with an HTTPS token; for ssh, the login name used when the
    /// remote's URL names none.
    pub username: String,
    pub credential: String,
    /// The forge's web API, for the pull request tools. `None` uses the
    /// bundled preset for a well-known origin (github.com, gitlab.com,
    /// codeberg.org, gitea.com), and leaves other forges without pull
    /// request tools.
    #[serde(default)]
    pub forge: Option<ForgeApi>,
}

/// Which API a forge speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ForgeKind {
    /// GitHub's REST API (github.com or GitHub Enterprise Server).
    GitHub,
    /// GitLab's REST API, version 4.
    GitLab,
    /// Gitea's REST API, version 1, which Forgejo also speaks.
    #[serde(alias = "Forgejo")]
    Gitea,
}
impl ForgeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Gitea => "Gitea or Forgejo",
        }
    }
}

/// Where a forge's web API is. The git credential's vault credential is
/// sent to it as a bearer token, so it must also be bound to `api`'s
/// origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeApi {
    pub kind: ForgeKind,
    /// The API's base URL, such as `https://api.github.com` or
    /// `https://gitlab.example/api/v4`.
    pub api: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub revision: u64,
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub provider_presets: ProviderPresetList,
    #[serde(default)]
    pub backends: Vec<BackendConfig>,
    #[serde(default)]
    pub messengers: Vec<MessengerConfig>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    /// Web search services the native `web_search` tool may query.
    #[serde(default)]
    pub search_services: Vec<web_search::SearchConfig>,
    /// Enabled skills by name, each pinned to the SHA-256 of the `SKILL.md`
    /// the user approved. Any edit to a skill disables it until re-approved.
    #[serde(default)]
    pub enabled_skills: std::collections::BTreeMap<String, String>,
    /// Enabled skills of each project's `.agent206/skills` directory, by
    /// project and then name, pinned like [`Settings::enabled_skills`]. An
    /// approval applies only to conversations in that project.
    #[serde(default)]
    pub enabled_project_skills:
        std::collections::BTreeMap<Id, std::collections::BTreeMap<String, String>>,
    /// Absolute directories, beyond `/usr/bin` and `/bin`, whose programs
    /// sandboxed commands may run read-only, such as a Homebrew prefix or a
    /// toolchain. The gateway stores them canonicalized.
    #[serde(default)]
    pub program_directories: Vec<std::path::PathBuf>,
    /// The vault credentials `git_push` sends to each forge, by origin.
    #[serde(default)]
    pub git_credentials: Vec<GitCredential>,
    /// Conversations the user pinned to the top of the conversation list,
    /// most recently pinned first. Every client shows the same pins; an id
    /// whose conversation is gone is ignored.
    #[serde(default)]
    pub pinned_threads: Vec<Id>,
    /// Folders agents may use outside a project (FILE-001). Changed only by
    /// the user's own grant, answer and revoke commands, never a settings
    /// save.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_grants: Vec<folders::FolderGrant>,
    /// Canonical workspace directory paths explicitly trusted (or restricted)
    /// by the user (AUTH-039, D-31). Changed only by the user's
    /// [`Command::SetWorkspaceTrust`] command, never by [`Command::SaveSettings`]
    /// or any agent tool (AUTH-004).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub trusted_workspaces: BTreeMap<String, trust::WorkspaceTrustRecord>,
    pub prompts: Vec<ModePrompt>,
    /// Optional user-selected default model for new conversations (API-discovered, never hardcoded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<ModelKey>,
    /// Default per-reply tool budget applied to new conversations.
    #[serde(default)]
    pub default_tool_budget: ToolBudget,
    pub theme_design: String,
    pub theme_palette: Option<String>,
    pub theme_scheme: String,
    pub theme_contrast: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            revision: 0,
            providers: vec![],
            provider_presets: ProviderPresetList::default(),
            backends: vec![],
            messengers: vec![],
            mcp_servers: vec![],
            search_services: vec![],
            enabled_skills: Default::default(),
            enabled_project_skills: Default::default(),
            program_directories: vec![],
            git_credentials: vec![],
            pinned_threads: vec![],
            folder_grants: vec![],
            trusted_workspaces: BTreeMap::new(),
            prompts: Mode::ALL
                .into_iter()
                .map(|mode| ModePrompt {
                    mode,
                    prompt: mode.default_prompt().into(),
                    default_capabilities: None,
                })
                .collect(),
            default_model: None,
            default_tool_budget: ToolBudget::default(),
            theme_design: "helix".into(),
            theme_palette: None,
            theme_scheme: "system".into(),
            theme_contrast: "system".into(),
        }
    }
}
impl Settings {
    /// Default capabilities for a new conversation in `mode`, clamped to `mode.ceiling()`.
    pub fn default_capabilities_for(&self, mode: Mode) -> BTreeSet<Capability> {
        if let Some(entry) = self.prompts.iter().find(|p| p.mode == mode) {
            entry.effective_capabilities()
        } else {
            mode.default_capabilities()
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    User,
    Assistant,
    System,
    Tool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunState {
    Idle,
    Running,
    /// Cancellation has been requested; the run is stopping until it settles
    /// as [`RunState::Cancelled`] (GW-009).
    Cancelling,
    Complete,
    Failed,
    Cancelled,
}
impl RunState {
    /// Whether this conversation currently has an active run in flight
    /// (`Running` or `Cancelling`).
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::Cancelling)
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextAttachment {
    pub name: String,
    pub text: String,
    /// Set when the gateway read the text from a file or folder on its own
    /// host that the user named ([`Command::AttachPaths`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<AttachedPath>,
    /// Kinds of credential-shaped text the gateway removed from `text`, in
    /// name order, each once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redacted: Vec<String>,
}
impl TextAttachment {
    /// A text document a client read itself.
    pub fn new(name: String, text: String) -> Self {
        Self {
            name,
            text,
            path: None,
            redacted: Vec::new(),
        }
    }
}
/// Whether an attached path is a file or a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    File,
    Directory,
}
/// Where the gateway read an attachment from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedPath {
    /// The canonical path on the gateway's host.
    pub path: String,
    pub kind: PathKind,
    /// Files whose contents the attachment includes.
    pub included: u32,
    /// Files listed whose contents were left out: binary files, images and
    /// files that did not fit the message's budget.
    pub omitted: u32,
    /// The listing stopped before the end of the folder.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}
/// One completion for a path the user is typing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSuggestion {
    /// The path as the user would type it, a folder ending in `/`.
    pub path: String,
    pub kind: PathKind,
}
/// What [`Command::AttachPaths`] read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AttachedPaths {
    pub attachments: Vec<TextAttachment>,
    pub images: Vec<ImageAttachment>,
}
/// The largest image the gateway stores, in bytes: base64-encoded, one image
/// and its message still fit in a provider request the vault broker carries.
pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// The most images one message carries.
pub const MAX_IMAGES: usize = 4;
/// An image format the gateway accepts, recognised from the file's own
/// bytes rather than its name or a client's claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageType {
    Png,
    Jpeg,
    Gif,
    Webp,
}
impl ImageType {
    /// The format whose signature `bytes` starts with.
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            Some(Self::Webp)
        } else {
            None
        }
    }
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}
/// An image attached to a user message. The gateway keeps its bytes outside
/// the conversation, named by their SHA-256 digest; `Command::StageImage`
/// stores them and returns this description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub name: String,
    pub media_type: ImageType,
    /// Lowercase hexadecimal SHA-256 of the bytes.
    pub digest: String,
    pub size: u64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: Id,
    pub role: Role,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<TextAttachment>,
    /// Images attached to a user message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    pub at: u64,
    #[serde(default)]
    pub backend: CodingBackend,
    /// Tool calls an assistant message requested, with their outcomes.
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    /// Set on a [`Role::System`] message whose text is a model-written
    /// summary of every message before it. Native runs send the model the
    /// latest summary and the messages after it; the earlier messages stay
    /// in the thread for the user.
    #[serde(default)]
    pub compaction: Option<Compaction>,
    /// The reasoning text a model streamed before or between its reply,
    /// for display only: it is never sent back to a model.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning: String,
    /// The model streamed more reasoning than a message keeps; the rest was
    /// not recorded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reasoning_shortened: bool,
    /// When the gateway measured this message's work (RUN-080): for a
    /// reply, its model response; for a user message that started a run,
    /// that run. `None` for messages recorded before timings were kept and
    /// for messages that started no run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<Timing>,
}
/// Milliseconds since the Unix epoch by the gateway's clock.
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}
/// When one step of a run began and ended, by the gateway's clock in
/// milliseconds since the Unix epoch (RUN-080..084). Clients show the
/// difference, never compare these with their own clock to measure a
/// finished step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timing {
    /// When the step began: a model request was sent, a tool call started,
    /// or a run was admitted.
    pub started: u64,
    /// For a model response, when its first text or reasoning arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_output: Option<u64>,
    /// When the step ended, however it ended. `None` while it runs, and
    /// for a step a gateway restart interrupted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<u64>,
    /// For a model response, the output tokens its provider reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}
impl Timing {
    /// A step that began at `started`.
    pub fn starting(started: u64) -> Self {
        Self {
            started,
            ..Self::default()
        }
    }
    /// How long the finished step took, in milliseconds.
    pub fn duration(&self) -> Option<u64> {
        self.finished.map(|end| end.saturating_sub(self.started))
    }
    /// A finished model response's output tokens per second, measured from
    /// its first output (or its start, when nothing streamed) to its end.
    /// `None` without a reported token count or a measurable span.
    pub fn tokens_per_second(&self) -> Option<f64> {
        let tokens = self.output_tokens.filter(|tokens| *tokens > 0)?;
        let from = self.first_output.unwrap_or(self.started);
        let millis = self.finished?.checked_sub(from).filter(|ms| *ms > 0)?;
        Some(tokens as f64 * 1000.0 / millis as f64)
    }
}
impl Message {
    pub fn new(role: Role, text: String, at: u64, backend: CodingBackend) -> Self {
        Self {
            id: Id::new_v4(),
            role,
            text,
            attachments: vec![],
            images: vec![],
            at,
            backend,
            tool_calls: vec![],
            compaction: None,
            reasoning: String::new(),
            reasoning_shortened: false,
            timing: None,
        }
    }
}
/// A policy choice, not a model fact: a native run compacts its earlier
/// messages before its next request once the previous request's reported
/// input tokens exceed this percentage of the model's API-reported context
/// limit. With no reported limit or input count there is no automatic
/// compaction. RustyClaw uses the same 75%.
pub const COMPACTION_THRESHOLD_PERCENT: u64 = 75;
/// Why a conversation's earlier messages were summarized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// The previous model request used more than the gateway's compaction
    /// threshold of the API-reported context limit.
    Automatic,
    /// The user asked for it (`CompactThread`).
    Manual,
}
/// What one compaction summarized and what it cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Compaction {
    pub trigger: CompactionTrigger,
    /// Messages this summary covers that no earlier summary covered.
    pub messages: u32,
    /// The latest summary it folded in, if there was one.
    pub previous: Option<Id>,
    /// The last request's input tokens when it started (unknown when the
    /// provider did not report them).
    pub input_tokens: Option<u64>,
    /// The model's API-reported context limit when it started, if known.
    pub context_limit: Option<u64>,
    /// The summarization request's own usage.
    pub usage: Usage,
    /// Set when the summary covers earlier rounds of a turn in progress: the
    /// user message that started that turn. It is not covered, and is sent
    /// verbatim with the summary ahead of the rounds kept after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Id>,
}
/// What happened to one project instruction file a native run looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionStatus {
    Included,
    /// Only the first `bytes` were included.
    Truncated,
    /// Not included; `error` says why.
    Skipped,
}
/// Provenance of one project instruction file in a native run's system prompt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstructionFile {
    /// Relative to the project root.
    pub path: String,
    pub status: InstructionStatus,
    /// Bytes included in the prompt.
    pub bytes: u64,
    /// The file's size on disk, when it could be read.
    pub size: Option<u64>,
    /// SHA-256 of the included text.
    pub sha256: Option<String>,
    pub error: Option<ErrorReport>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost: Option<f64>,
}
/// A running sum of one usage figure, with how many reports left it out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Tally<T> {
    /// The sum of every reported value.
    pub sum: T,
    /// Reports that did not include this figure.
    pub unreported: u64,
    /// Reports that did. Those from before this was kept are missing from
    /// it, though not from `sum`.
    #[serde(default)]
    pub reported: u64,
}
impl<T: Copy + std::ops::Add<Output = T>> Tally<T> {
    fn add(&mut self, value: Option<T>) {
        match value {
            Some(value) => {
                self.sum = self.sum + value;
                self.reported += 1;
            }
            None => self.unreported += 1,
        }
    }
    fn merge(&mut self, other: &Self) {
        self.sum = self.sum + other.sum;
        self.unreported += other.unreported;
        self.reported += other.reported;
    }
    /// The sum of what was reported, even a sum of nothing, or `None` when no
    /// report included this figure. It is a lower bound unless
    /// [`UsageTotal::exact`] gives it too.
    pub fn at_least(&self) -> Option<T>
    where
        T: Default + PartialEq,
    {
        (self.reported > 0 || self.sum != T::default()).then_some(self.sum)
    }
    /// The sum, when every counted report included this figure. See
    /// [`UsageTotal::exact`] for whether it is the whole of what was used.
    pub fn exact(&self) -> Option<T> {
        (self.unreported == 0).then_some(self.sum)
    }
}
/// The costs one provider reported, in that provider's own units.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderCost {
    pub provider: Id,
    pub cost: Tally<f64>,
}
/// Everything a conversation's model use has reported, over every run:
/// replies, tool rounds, summaries and coding-backend runs, whether the
/// run finished or not. Only provider-reported figures are summed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTotal {
    /// Whether counting began when the conversation did. A conversation
    /// created before totals were kept has earlier requests uncounted.
    pub from_start: bool,
    /// Finished model responses, and coding-backend runs, that reported
    /// usage or could have.
    pub reports: u64,
    /// Requests that reached a provider but ended without a finished
    /// response: failed or cancelled. A provider may have charged for them;
    /// none reported it.
    pub incomplete: u64,
    pub input_tokens: Tally<u64>,
    pub output_tokens: Tally<u64>,
    /// Costs by provider: units differ between providers, so they are
    /// never added together.
    pub costs: Vec<ProviderCost>,
}
impl UsageTotal {
    /// The total of a conversation that has just begun.
    pub fn started() -> Self {
        Self {
            from_start: true,
            ..Self::default()
        }
    }
    fn cost_of(&mut self, provider: Id) -> &mut Tally<f64> {
        let at = match self.costs.iter().position(|c| c.provider == provider) {
            Some(at) => at,
            None => {
                self.costs.push(ProviderCost {
                    provider,
                    cost: Tally::default(),
                });
                self.costs.len() - 1
            }
        };
        &mut self.costs[at].cost
    }
    /// Count one finished response's reported usage from `provider`.
    pub fn record(&mut self, provider: Id, usage: &Usage) {
        self.reports += 1;
        self.input_tokens.add(usage.input_tokens);
        self.output_tokens.add(usage.output_tokens);
        self.cost_of(provider).add(usage.cost);
    }
    /// Count a request that ended without a finished response.
    pub fn record_incomplete(&mut self) {
        self.incomplete += 1;
    }
    /// Whether every request since the conversation began reported usage.
    pub fn complete(&self) -> bool {
        self.from_start && self.incomplete == 0
    }
    /// `tally`'s sum, when it is the whole of what was used: counted from
    /// the start, every request finished, and every report included it.
    pub fn exact<T: Copy + std::ops::Add<Output = T>>(&self, tally: &Tally<T>) -> Option<T> {
        tally.exact().filter(|_| self.complete())
    }
    /// Add another conversation's total, such as a subagent's.
    pub fn merge(&mut self, other: &Self) {
        self.from_start &= other.from_start;
        self.reports += other.reports;
        self.incomplete += other.incomplete;
        self.input_tokens.merge(&other.input_tokens);
        self.output_tokens.merge(&other.output_tokens);
        for cost in &other.costs {
            self.cost_of(cost.provider).merge(&cost.cost);
        }
    }
    /// The total of `root` and every subagent conversation below it.
    pub fn with_subagents(threads: &[Thread], root: Id) -> Self {
        let mut total = Self::started();
        let mut pending = vec![root];
        let mut seen = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            if let Some(thread) = threads.iter().find(|t| t.id == id) {
                total.merge(&thread.usage_total);
            }
            pending.extend(
                threads
                    .iter()
                    .filter(|t| t.parent == Some(id))
                    .map(|t| t.id),
            );
        }
        total
    }
}
/// Structured recovery target recorded alongside [`Thread::error`] when a run
/// failed because the configured coding backend's own executable, installation
/// folder, or adapter entry point could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendPathFailure {
    pub backend: CodingBackend,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: Id,
    pub project: Option<Id>,
    pub parent: Option<Id>,
    pub title: String,
    pub mode: Mode,
    pub model: Option<ModelKey>,
    pub subagent_models: BTreeSet<ModelKey>,
    pub grant: Grant,
    pub messages: Vec<Message>,
    pub state: RunState,
    /// The latest model request alone: what the context window holds.
    pub usage: Option<Usage>,
    /// Every model request of the latest run summed: what the run cost. A
    /// count any request did not report makes its total unknown.
    #[serde(default)]
    pub run_usage: Option<Usage>,
    /// Every model request the conversation has made.
    #[serde(default)]
    pub usage_total: UsageTotal,
    /// While the run waits on a model response, or on a coding backend's
    /// run, when its request was sent (milliseconds since the Unix epoch,
    /// RUN-082). Cleared when the response ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_started: Option<u64>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub backend: CodingBackend,
    /// The configured ACP agent a thread on [`CodingBackend::Acp`] runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_agent: Option<String>,
    /// Working directory metadata supplied when this conversation was created
    /// or forked via ACP (`session/new` / `session/fork`). Used only for ACP
    /// session listing and filtering; never grants filesystem or project access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_cwd: Option<String>,
    #[serde(default)]
    pub backend_activity: Option<String>,
    /// Why the most recent run failed, cleared when a new run starts.
    #[serde(default)]
    pub error: Option<ErrorReport>,
    /// Set alongside [`Self::error`] when the failed run could not resolve the
    /// configured coding backend's own executable, installation directory, or
    /// adapter script (never for a missing project folder or other errors).
    /// Cleared on the next run; switching backends does not retarget it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_path_failure: Option<BackendPathFailure>,
    /// The user's per-tool permissions; a tool not listed is denied. In an
    /// agent's conversation these come from its staffing on the project and
    /// count only for tools that use a capability toward the project.
    #[serde(default)]
    pub tool_permissions: BTreeMap<String, ToolPermission>,
    /// In an agent's conversation, the agent's own settings, for tools that
    /// use no capability toward a project (AGT-034, D-14).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_tool_permissions: BTreeMap<String, ToolPermission>,
    #[serde(default)]
    pub tool_budget: ToolBudget,
    /// Tool calls of the current run waiting for the user.
    #[serde(default)]
    pub approvals: Vec<ApprovalRequest>,
    /// Questions the current run asked the user and is waiting on.
    #[serde(default)]
    pub prompts: Vec<UserPrompt>,
    /// Folders the current run asked the user for and is waiting on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_requests: Vec<folders::FolderRequest>,
    /// Changes the conversation's agent asked the user for with
    /// `app_request`: open ones until the user settles them, then the
    /// newest settled ones (docs/spec/app.md, APP-022).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_requests: Vec<app::AppRequest>,
    /// The messenger chat this thread converses with, if any.
    #[serde(default)]
    pub chat: Option<Box<ChatBinding>>,
    /// Project instruction files the latest native run looked for, and what
    /// it did with each. Empty when the run could not read the project.
    #[serde(default)]
    pub instructions: Vec<InstructionFile>,
    /// While a user-requested compaction marks the thread `Running`, the
    /// state it restores afterwards, so a restart restores it too rather
    /// than reporting an interrupted run.
    #[serde(default)]
    pub compacting: Option<RunState>,
    /// When the latest pre-compaction memory flush was offered: the summary
    /// that was then the latest (`None` before the first). A flush is
    /// offered once for each summary, before the next one is made.
    #[serde(default)]
    pub memory_flush: Option<MemoryFlush>,
    /// Messages sent to the running native run with `Steer`, waiting for the
    /// run to reach its next round, where they join `messages` in order.
    #[serde(default)]
    pub steering: Vec<Message>,
    /// The user paused this conversation's work with `PauseRun`: its native
    /// run, and those of its subagents, wait before their next model round
    /// until `ResumeRun`. Cleared when the conversation's run ends.
    #[serde(default)]
    pub paused: bool,
    /// The native run is waiting before its next model round because this
    /// conversation or an ancestor is paused.
    #[serde(default)]
    pub held: bool,
    /// The sealed environment this conversation lives in locked while its
    /// run was in progress, which stopped the run (ENV-022). Clients offer
    /// to resume it after unlock, never resume it unasked; cleared when the
    /// conversation's next run starts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped_by_lock: bool,
    /// The checklist the conversation's models keep with `plan_update`,
    /// shown to the user beside the conversation. Empty when there is none.
    #[serde(default)]
    pub plan: Vec<PlanStep>,
    /// The agent profile this subagent was started from, if any.
    #[serde(default)]
    pub profile: Option<Box<ThreadProfile>>,
    /// The agent team this subagent coordinates or works for, if any.
    #[serde(default)]
    pub team: Option<Box<ThreadTeam>>,
    /// The tools a helper's delegator named for its task (INV-011), when a
    /// model started it. A tool outside this set that the user has not set
    /// on this conversation is denied here and in every conversation it
    /// delegates to, instead of taking its own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named_tools: Option<BTreeSet<String>>,
    /// This agent conversation's helper models were set from its agent
    /// once (RUN-058): the ones it names, or its own model when it names
    /// none. They are not set again, so a model the user removes later
    /// stays removed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub helper_models_set: bool,
    /// How often this conversation's native runs ask before a tool call the
    /// user has not set (D-21, AUTH-035). Set only by the user; a helper
    /// starts with its parent's.
    #[serde(default, skip_serializing_if = "is_default_approval")]
    pub approval_mode: ApprovalMode,
    /// The latest status this helper reported to the conversation that
    /// started it, with `helper_report` (RUN-059).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Box<HelperReport>>,
    /// The agent this conversation belongs to, as its definition was when
    /// the conversation started (AGT-006). Its authority comes from the
    /// agent's staffing on the conversation's project, never from this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Box<agents::ThreadAgent>>,
    /// For a helper of an agent's run, the agent definition it works as
    /// (RUN-050, RUN-053): its own agent's, or one it borrowed from its
    /// agent's routes. Only its prompt and ceiling come from it; whose work
    /// it is stays the ancestor that carries the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub works_as: Option<Box<agents::ThreadAgent>>,
    /// User-managed metadata annotations (archive, star, tags, group) (GW-009).
    #[serde(default, skip_serializing_if = "ThreadAnnotations::is_empty")]
    pub annotations: ThreadAnnotations,
    /// Provenance of a forked conversation: `(source_thread_id, up_to_message_id)`
    /// (RUN-005).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "threads::forked_from_serde"
    )]
    pub forked_from: Option<(Id, Option<Id>)>,
    /// Seconds since the Unix epoch when this thread was created (`0` for legacy threads).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub created_at: u64,
    /// Seconds since the Unix epoch when this thread last changed (`0` for legacy threads).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub updated_at: u64,
}
/// Most bytes of a helper report's `status`.
pub const MAX_REPORT_STATUS: usize = 280;
/// Most bytes of a helper report's `detail`.
pub const MAX_REPORT_DETAIL: usize = 4096;
/// A status a helper reported to the conversation that started it (RUN-059).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperReport {
    /// One line on where its work stands.
    pub status: String,
    /// Findings or what it is blocked on, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// How far through the task it thinks it is, 0–100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    /// Seconds since the Unix epoch.
    pub at: u64,
    /// Counts this helper's reports from 1, so a reader can tell a new one.
    pub number: u64,
}
/// One step of a conversation's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: PlanStatus,
}
/// How far a plan step has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Done,
}
impl PlanStatus {
    pub const ALL: [Self; 3] = [Self::Pending, Self::InProgress, Self::Done];
    /// The name models and the API use.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "Not started",
            Self::InProgress => "In progress",
            Self::Done => "Done",
        }
    }
}
/// A pre-compaction memory flush offered to a native run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFlush {
    /// The latest compaction summary when the flush was offered.
    pub after: Option<Id>,
}
fn is_default_approval(mode: &ApprovalMode) -> bool {
    *mode == ApprovalMode::default()
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Thread {
    /// The grants it keeps when it moves to `backend`: those it can be held
    /// to there.
    pub fn kept_on(&self, backend: CodingBackend) -> BTreeSet<Capability> {
        let offered = backend.grantable();
        let granted = self.grant.capabilities.iter().copied();
        granted.filter(|grant| offered.contains(grant)).collect()
    }

    /// The user's setting of tool `name`, which uses `capabilities`: in an
    /// agent's conversation, its staffing's for a tool that acts on the
    /// project and the agent's own for any other (AGT-034); elsewhere the
    /// conversation's. A staffing saved before D-14 may still deny or ask
    /// for a tool beyond the project: that only narrows the agent's
    /// setting, never widens it, so an upgrade loses no denial.
    pub fn tool_setting(
        &self,
        name: &str,
        capabilities: &BTreeSet<Capability>,
    ) -> Option<ToolPermission> {
        let staffing = self.tool_permissions.get(name).copied();
        if self.agent.is_none() || capabilities.iter().any(|c| c.toward_project()) {
            return staffing;
        }
        let agent = self.agent_tool_permissions.get(name).copied();
        match staffing {
            Some(narrower @ (ToolPermission::Deny | ToolPermission::Ask)) => {
                Some(agent.map_or(narrower, |a| a.min(narrower)))
            }
            _ => agent,
        }
    }
    /// Every tool either source sets, each at its strictest setting: what a
    /// helper may copy from this conversation without widening anything.
    pub fn strictest_tool_settings(&self) -> BTreeMap<String, ToolPermission> {
        let mut all = self.tool_permissions.clone();
        for (name, permission) in &self.agent_tool_permissions {
            all.entry(name.clone())
                .and_modify(|p| *p = (*p).min(*permission))
                .or_insert(*permission);
        }
        all
    }
    /// The strictest setting of tool `name` either source gives, for a
    /// caller that does not know the tool's capabilities: never looser than
    /// [`Self::tool_setting`].
    pub fn strictest_tool_setting(&self, name: &str) -> Option<ToolPermission> {
        match (
            self.tool_permissions.get(name),
            self.agent_tool_permissions.get(name),
        ) {
            (Some(a), Some(b)) => Some((*a).min(*b)),
            (a, b) => a.or(b).copied(),
        }
    }
    /// The latest compaction summary in the conversation, if any.
    pub fn latest_compaction(&self) -> Option<Id> {
        self.messages
            .iter()
            .rev()
            .find(|m| m.compaction.is_some())
            .map(|m| m.id)
    }
    /// Effective last-activity timestamp in seconds since the Unix epoch,
    /// falling back to the latest message timestamp for legacy threads.
    pub fn effective_updated_at(&self) -> u64 {
        let last_msg = self.messages.last().map_or(0, |m| m.at);
        self.updated_at.max(self.created_at).max(last_msg)
    }
    pub fn new(title: String, mode: Mode) -> Self {
        Self {
            id: Id::new_v4(),
            project: None,
            parent: None,
            title,
            mode,
            model: None,
            subagent_models: BTreeSet::new(),
            grant: Grant::default(),
            messages: vec![],
            state: RunState::Idle,
            usage: None,
            run_usage: None,
            usage_total: UsageTotal::started(),
            model_started: None,
            effort: None,
            backend: CodingBackend::Native,
            acp_agent: None,
            acp_cwd: None,
            backend_activity: None,
            error: None,
            backend_path_failure: None,
            tool_permissions: BTreeMap::new(),
            agent_tool_permissions: BTreeMap::new(),
            tool_budget: ToolBudget::default(),
            approvals: vec![],
            prompts: vec![],
            folder_requests: vec![],
            app_requests: vec![],
            chat: None,
            instructions: vec![],
            compacting: None,
            memory_flush: None,
            steering: vec![],
            paused: false,
            held: false,
            stopped_by_lock: false,
            plan: vec![],
            profile: None,
            team: None,
            named_tools: None,
            helper_models_set: false,
            approval_mode: ApprovalMode::default(),
            report: None,
            agent: None,
            works_as: None,
            annotations: ThreadAnnotations::default(),
            forked_from: None,
            created_at: 0,
            updated_at: 0,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: Id,
    pub name: String,
    pub root: String,
    pub manager: Id,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadState {
    Queued,
    Running,
    Paused,
    Complete,
    Failed,
    Cancelled,
}
impl DownloadState {
    /// Actively transferring or waiting to start.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
    /// Still incomplete (queued, running, or paused), so it can be cancelled or resumed.
    pub fn is_incomplete(&self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Paused)
    }
    /// How the clients say it, and in which color.
    pub fn words(&self) -> (words::Tone, &'static str) {
        match self {
            Self::Queued => (words::Tone::Neutral, "Queued"),
            Self::Running => (words::Tone::Accent, "Downloading"),
            Self::Paused => (words::Tone::Warning, "Paused"),
            Self::Complete => (words::Tone::Success, "Done"),
            Self::Failed => (words::Tone::Danger, "Failed"),
            Self::Cancelled => (words::Tone::Warning, "Cancelled"),
        }
    }
}
/// How a download transfers bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadTransport {
    #[default]
    Http,
    BitTorrent,
}
/// Multi-chunk model group membership for one shard of a split model download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadGroup {
    pub id: Id,
    pub label: String,
    pub part_index: u16,
    pub part_total: u16,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Download {
    pub id: Id,
    pub name: String,
    pub source: String,
    pub received: u64,
    pub total: Option<u64>,
    pub state: DownloadState,
    /// Flattened failure text, kept for clients that predate `failure`.
    pub error: Option<String>,
    pub sha256: Option<String>,
    #[serde(default)]
    pub failure: Option<ErrorReport>,
    /// Target Joshua instance when this download populates an engine's model directory.
    #[serde(default)]
    pub joshua_instance: Option<Id>,
    /// Multi-chunk model group metadata when this file is part of a split model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Box<DownloadGroup>>,
    /// Whether this download supports Pause and Resume.
    #[serde(default)]
    pub resumable: bool,
    /// Underlying transfer transport (HTTPS or BitTorrent P2P).
    #[serde(default)]
    pub transport: DownloadTransport,
    /// Active BitTorrent peer count while transferring over P2P.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<u32>,
}
impl Download {
    /// The file name an address ends in, to save it under.
    pub fn name_in(address: &str) -> Option<String> {
        let path = address.trim().split(['?', '#']).next()?;
        let last = path.trim_end_matches('/').rsplit('/').next()?;
        (!last.is_empty() && !last.contains(':')).then(|| last.to_owned())
    }
    /// Record a failure in both the structured and the legacy text field.
    pub fn fail(&mut self, report: ErrorReport) {
        self.error = Some(report.detail());
        self.failure = Some(report);
    }
    /// The structured failure, or one recovered from legacy text.
    pub fn failure_report(&self) -> Option<ErrorReport> {
        legacy_failure(&self.failure, &self.error)
    }
    /// Group identifier when this download is one shard of a multi-chunk model.
    pub fn group_id(&self) -> Option<Id> {
        self.group.as_ref().map(|g| g.id)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Capabilities the manifest requests. Requesting grants nothing.
    pub capabilities: BTreeSet<Capability>,
    pub enabled: bool,
    #[serde(default)]
    pub version: String,
    /// Capabilities the user granted; always a subset of `capabilities`.
    #[serde(default)]
    pub granted: BTreeSet<Capability>,
    #[serde(default)]
    pub tools: Vec<extension::ToolSpec>,
    #[serde(default)]
    pub panels: Vec<extension::PanelSpec>,
    #[serde(default)]
    pub triggers: Vec<extension::TriggerSpec>,
    #[serde(default)]
    pub hooks: Vec<extension::HookSpec>,
    /// Where the `network` permission may connect; `*` is any public host.
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub source: PluginSource,
}
/// Largest `plugin.toml` sent with [`Command::InstallExtension`].
pub const MAX_EXTENSION_MANIFEST: usize = 64 * 1024;
/// Largest module sent with [`Command::InstallExtension`]; with its manifest
/// it fits one protocol frame.
pub const MAX_EXTENSION_MODULE: usize = 3 * 1024 * 1024;
/// Where an extension's package came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginSource {
    /// Compiled into this application.
    #[default]
    Bundled,
    /// Installed by the user. `digest` is the SHA-256 of the stored package,
    /// which the gateway verifies before every run.
    Installed { digest: String },
}
/// Most packages agents may leave waiting for review at once.
pub const MAX_EXTENSION_PROPOSALS: usize = 8;
/// A package an agent prepared, waiting for the user's review. It grants
/// nothing and never runs; installing it is a user operation, and it arrives
/// disabled with nothing granted, even when it updates an installed extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionProposal {
    /// SHA-256 of the stored package; pass it to [`Command::InstallProposal`].
    pub digest: String,
    /// What the package declares. Text fields are written by its author.
    pub summary: PluginSummary,
    /// The conversation whose agent prepared it.
    pub thread: Id,
    pub proposed_at: u64,
}
/// A skill installed in the gateway's profile, as the user reviews it.
/// Text fields are written by the skill's author.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSummary {
    /// The skill's directory name, which is also its name.
    pub name: String,
    pub description: Option<String>,
    pub emoji: Option<String>,
    /// Enabled, and unchanged since the user approved it.
    pub enabled: bool,
    /// Enabled once, but the package changed since; not offered until re-enabled.
    pub changed: bool,
    /// Content digest of the package as it is now; approving requires it.
    pub digest: Option<String>,
    /// Requirements this gateway's computer does not meet.
    pub unmet: Vec<String>,
    /// Environment variables the author expects; tools never inherit them.
    pub expects_env: Vec<String>,
    /// Why the skill could not be read.
    pub failure: Option<ErrorReport>,
    /// What the pre-install audit found in the package, for the user's review.
    #[serde(default)]
    pub audit: AuditReport,
}
/// The exact package a user reviews, with the digest that approves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillText {
    pub name: String,
    pub text: String,
    /// Content digest of this package; pass it to [`Command::SetSkillEnabled`].
    pub digest: String,
    #[serde(default)]
    pub files: Vec<SkillReviewFile>,
    #[serde(default)]
    pub audit: AuditReport,
}
/// A supporting file in the exact package snapshot being approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillReviewFile {
    pub path: String,
    pub bytes: u64,
    /// Binary content is listed, but never interpreted or executed.
    pub text: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub settings: Settings,
    pub threads: Vec<Thread>,
    pub projects: Vec<Project>,
    pub catalogs: Vec<Catalog>,
    pub downloads: Vec<Download>,
    pub plugins: Vec<PluginSummary>,
    pub last_event: u64,
    #[serde(default)]
    pub managed_joshua_provider: Option<Id>,
    /// Configured Joshua engine instances and their live runtime status.
    #[serde(default)]
    pub joshua_instances: Vec<JoshuaInstanceState>,
    /// Runtime state of configured messengers; never a grant.
    #[serde(default)]
    pub messengers: Vec<MessengerStatus>,
    /// Runtime state of configured MCP servers; never a grant.
    #[serde(default)]
    pub mcp_servers: Vec<McpServerStatus>,
    /// Scheduled messages.
    #[serde(default)]
    pub jobs: Vec<Job>,
    /// Extension packages agents prepared, waiting for the user.
    #[serde(default)]
    pub extension_proposals: Vec<ExtensionProposal>,
    /// Project goals.
    #[serde(default)]
    pub goals: Vec<Goal>,
    /// Work assigned to profiles or teams.
    #[serde(default)]
    pub work_items: Vec<WorkItem>,
    /// Agents staffed on projects (AGT-030).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub staffing: Vec<Staffing>,
    /// Open tickets the user has to act on, in any project, newest first and
    /// as many as fit (TKT-070). The gateway fills it in for clients and
    /// stores none of it; empty from older gateways.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_tickets: Vec<tickets::TicketSummary>,
}
impl Snapshot {
    /// The conversation with this id.
    pub fn thread(&self, id: Id) -> Option<&Thread> {
        self.threads.iter().find(|thread| thread.id == id)
    }
    /// Every model the connected providers' catalogs list.
    pub fn models(&self) -> impl Iterator<Item = &ModelInfo> {
        self.catalogs.iter().flat_map(|catalog| &catalog.models)
    }
    /// The catalog entry for this model, if its provider still lists it.
    pub fn model(&self, key: &ModelKey) -> Option<&ModelInfo> {
        self.models().find(|model| &model.key == key)
    }
    /// The catalog of this provider connection.
    pub fn catalog(&self, provider: Id) -> Option<&Catalog> {
        self.catalogs
            .iter()
            .find(|catalog| catalog.provider == provider)
    }
    /// The installed or bundled extension with this id.
    pub fn plugin(&self, id: &str) -> Option<&PluginSummary> {
        self.plugins.iter().find(|plugin| plugin.id == id)
    }
    /// The provider connection with this id.
    pub fn provider(&self, id: Id) -> Option<&ProviderConfig> {
        self.settings
            .providers
            .iter()
            .find(|provider| provider.id == id)
    }
    /// The Joshua engine instance with this id.
    pub fn joshua_instance(&self, id: Id) -> Option<&JoshuaInstanceState> {
        self.joshua_instances
            .iter()
            .find(|instance| instance.config.id == id)
    }
    /// Whether `provider` is currently owned by a managed running Joshua instance.
    pub fn is_managed_joshua_provider(&self, provider: Id) -> bool {
        self.managed_joshua_provider == Some(provider)
            || self.joshua_instances.iter().any(|instance| {
                instance.provider_id == Some(provider) && instance.run_state.is_managed_running()
            })
    }
    /// Retire a single provider owned by a managed Joshua process, including its model grants.
    pub fn clear_managed_joshua_provider(&mut self, provider: Id) -> bool {
        let had = self.settings.providers.iter().any(|p| p.id == provider)
            || self.catalogs.iter().any(|c| c.provider == provider);
        if self.managed_joshua_provider == Some(provider) {
            self.managed_joshua_provider = None;
        }
        for instance in &mut self.joshua_instances {
            if instance.provider_id == Some(provider) {
                instance.provider_id = None;
            }
        }
        self.settings.providers.retain(|entry| entry.id != provider);
        self.catalogs.retain(|catalog| catalog.provider != provider);
        for thread in &mut self.threads {
            if thread
                .model
                .as_ref()
                .is_some_and(|key| key.provider == provider)
            {
                thread.model = None;
                thread.effort = None;
                thread.usage = None;
                thread.run_usage = None;
            }
            thread
                .subagent_models
                .retain(|key| key.provider != provider);
            thread.grant.models.retain(|key| key.provider != provider);
        }
        if had {
            self.settings.revision += 1;
        }
        had
    }
    /// Reset all runtime-only Joshua state on gateway startup and retire any transient managed providers.
    ///
    /// Configuration-owned provider links (`auto_register_provider == true`) are preserved across
    /// gateway restarts so conversation model selections, grants, and external Joshua servers survive
    /// a restart intact.
    pub fn reset_runtime_joshua(&mut self) {
        self.clear_managed_joshua();
        let stale_providers: Vec<Id> = self
            .joshua_instances
            .iter()
            .filter(|instance| !instance.config.auto_register_provider)
            .filter_map(|instance| instance.provider_id)
            .collect();
        for instance in &mut self.joshua_instances {
            instance.run_state = JoshuaRunState::Stopped;
            instance.exposed = None;
            instance.deploy_running = false;
            if !instance.config.auto_register_provider {
                instance.provider_id = None;
            }
            for model in &mut instance.models {
                model.loaded = false;
                model.in_flight = None;
                model.max_concurrency = None;
            }
        }
        for provider in stale_providers {
            self.clear_managed_joshua_provider(provider);
        }
    }
    /// Retire only the connection owned by the managed process, including its model grants.
    pub fn clear_managed_joshua(&mut self) -> Option<Id> {
        let provider = self.managed_joshua_provider.take()?;
        self.clear_managed_joshua_provider(provider);
        Some(provider)
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub at: u64,
    pub kind: EventKind,
}
/// Most events one [`Command::Activity`] page holds.
pub const MAX_ACTIVITY: u32 = 100;
/// Journal events newest first, leaving out [progress
/// notices](EventKind::is_progress).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityPage {
    pub events: Vec<Event>,
    /// Older activity is still journaled before the last event here.
    pub more: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EventKind {
    ThreadChanged {
        id: Id,
    },
    /// A conversation was created by the user, a messenger or a delegating
    /// agent.
    ThreadCreated {
        id: Id,
    },
    /// A conversation's title changed; the thread has the new one.
    ThreadRenamed {
        id: Id,
    },
    /// A conversation was deleted by the user (GW-009).
    ThreadDeleted {
        id: Id,
    },
    /// A reply ended; `state` is `Complete`, `Failed` or `Cancelled`.
    RunEnded {
        thread: Id,
        state: RunState,
    },
    CatalogChanged {
        provider: Id,
    },
    DownloadChanged(Download),
    SettingsChanged,
    BackendActivity {
        thread: Id,
        title: String,
    },
    ProjectChanged {
        id: Id,
    },
    MessengerChanged {
        name: String,
    },
    McpServerChanged {
        name: String,
    },
    ExtensionChanged {
        id: String,
    },
    /// A tool call is waiting for the user; the request is in the thread.
    ApprovalRequested {
        thread: Id,
        approval: Id,
    },
    ApprovalResolved {
        thread: Id,
        approval: Id,
        outcome: ApprovalOutcome,
    },
    /// An agent asked the user a question; it is in the thread.
    PromptRequested {
        thread: Id,
        prompt: Id,
    },
    PromptResolved {
        thread: Id,
        prompt: Id,
        outcome: PromptOutcome,
    },
    /// An agent asked the user for a change; it is in the thread.
    AppRequested {
        thread: Id,
        request: Id,
    },
    /// The user settled an agent's request.
    AppRequestSettled {
        thread: Id,
        request: Id,
        state: app::AppRequestState,
    },
    /// A scheduled message was added, changed, ran or was removed.
    JobChanged {
        id: Id,
    },
    /// A project goal changed.
    GoalChanged {
        project: Id,
        goal: Id,
    },
    /// A project work item changed.
    WorkItemChanged {
        project: Id,
        item: Id,
    },
    /// A Joshua engine instance's configuration, runtime state, or model inventory changed.
    JoshuaChanged {
        id: Id,
    },
    /// A Joshua engine instance was removed.
    JoshuaRemoved {
        id: Id,
    },
    /// A decision graph was saved, enabled, disabled, run or deleted
    /// (GRF-010).
    GraphChanged {
        owner: graphs::GraphOwner,
        name: String,
    },
}

impl EventKind {
    /// Notices that only tell clients to re-read something that is still
    /// changing: conversation updates (sent while replies stream) and
    /// running-download progress. Activity views leave them out.
    pub fn is_progress(&self) -> bool {
        matches!(
            self,
            Self::ThreadChanged { .. }
                | Self::DownloadChanged(Download {
                    state: DownloadState::Running,
                    ..
                })
        )
    }
}

/// A capability the vault broker issues to the gateway for one unlock, so the
/// gateway (and nothing else) can ask the broker to spend bound credentials.
/// It is never journaled, logged or exposed back to clients.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BrokerPairing(zeroize::Zeroizing<String>);
impl BrokerPairing {
    pub fn new(token: String) -> Self {
        Self(zeroize::Zeroizing::new(token))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for BrokerPairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// CLI/GUI requests. Agent access must go through the narrower harness interface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    SetBackend {
        thread: Id,
        backend: CodingBackend,
        capabilities: BTreeSet<Capability>,
    },
    /// Run a thread on a configured ACP agent, with these grants.
    SetAcpAgent {
        thread: Id,
        agent: String,
        capabilities: BTreeSet<Capability>,
    },
    StartJoshua {
        label: String,
        model_file: String,
        port: u16,
        remote: Option<String>,
    },
    StopJoshua,
    JoshuaStatus,
    /// Create or update a configured Joshua engine instance.
    SaveJoshuaInstance {
        config: JoshuaInstanceConfig,
    },
    /// Remove a stopped Joshua engine instance.
    DeleteJoshuaInstance {
        id: Id,
    },
    /// Start a configured Joshua instance (`joshua serve --model-dir ...`) and register its provider.
    StartJoshuaInstance {
        id: Id,
    },
    /// Stop a managed Joshua instance. Refuses to stop externally-started servers.
    StopJoshuaInstance {
        id: Id,
    },
    /// Stop and restart a managed Joshua instance.
    RestartJoshuaInstance {
        id: Id,
    },
    /// Probe binary installation, process liveness, `/v1/models`, `/status`, and model directory.
    RefreshJoshuaInstance {
        id: Id,
    },
    /// Install or update `joshua` on the instance's host (local or SSH).
    InstallJoshua {
        id: Id,
        update: bool,
    },
    /// Load a model on a running Joshua instance (`POST /v1/models/load`).
    LoadJoshuaModel {
        instance_id: Id,
        model: String,
        n_ctx: Option<u32>,
    },
    /// Unload a model on a running Joshua instance (`POST /v1/models/unload`).
    UnloadJoshuaModel {
        instance_id: Id,
        model_id: String,
    },
    /// Delete an unloaded GGUF file from an instance's model directory.
    DeleteJoshuaModel {
        instance_id: Id,
        path: String,
    },
    /// Every `joshua serve` flag and joshua cargo feature, as the embedded
    /// engine's own option catalog describes them, for the instance settings.
    JoshuaOptions,
    /// Probe the gateway host for an installed coding agent's sandbox-safe paths.
    DetectCodingAgent {
        kind: CodingBackend,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// Start (or attach to an already-running) sandboxed vendor sign-in for a
    /// configured ACP coding agent.
    StartBackendLogin {
        agent: String,
    },
    /// Read the current status, bounded output, and detected `https://` URLs
    /// of a gateway-managed ACP agent sign-in session.
    BackendLoginStatus {
        session: Id,
    },
    /// Send interactive text (such as a verification code or Enter) to a
    /// running ACP agent sign-in session. Never journaled or logged.
    SendBackendLoginInput {
        session: Id,
        input: LoginInput,
    },
    /// Cancel a running ACP agent sign-in session and terminate its process.
    CancelBackendLogin {
        session: Id,
    },
    /// Search Hugging Face Hub for GGUF model repositories.
    SearchModelHub {
        query: String,
        limit: u16,
    },
    /// List GGUF files (quantizations, sizes, SHA-256 digests) in a Hugging Face Hub repo.
    ListHubModelFiles {
        repo_id: String,
    },
    /// Download a GGUF file from Hugging Face Hub into a Joshua instance's model directory.
    DownloadHubModel {
        instance_id: Id,
        repo_id: String,
        file_path: String,
    },
    /// List available OpenFace HTTPS catalog mirrors.
    ListOpenFaceMirrors,
    /// Search a model source (Hugging Face or OpenFace) for GGUF repositories.
    SearchModelSource {
        source: ModelSource,
        query: String,
        limit: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mirror: Option<String>,
    },
    /// List GGUF files in a repository on a model source (Hugging Face or OpenFace).
    ListModelSourceFiles {
        source: ModelSource,
        repo_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mirror: Option<String>,
    },
    /// Download one or more GGUF files (such as all shards of a split model) from
    /// a model source into a Joshua instance's model directory as a unified group.
    DownloadModelFiles {
        instance_id: Id,
        source: ModelSource,
        repo_id: String,
        file_paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mirror: Option<String>,
    },
    Snapshot,
    SaveSettings(Box<Settings>),
    /// Read-only review of a user-selected installation on the gateway host.
    PreviewImport {
        source: std::path::PathBuf,
    },
    /// Explicit adapter selection. Older gateways reject this opcode rather
    /// than silently interpreting another tool's directory as RustyClaw.
    PreviewSourceImport {
        tool: imports::Tool,
        source: std::path::PathBuf,
    },
    /// Apply only selected non-secret settings from a held, unchanged review.
    ApplyImport {
        review: Id,
        selection: imports::Selection,
    },
    RefreshCatalog {
        provider: Id,
    },
    CreateThread {
        title: String,
        mode: Mode,
    },
    /// Record editor working directory metadata for ACP session listing and
    /// filtering; never confers project attachment or workspace grants.
    SetAcpCwd {
        thread: Id,
        cwd: Option<String>,
    },
    SetSubagentModel {
        id: Id,
        model: ModelKey,
        allowed: bool,
    },
    RenameThread {
        id: Id,
        title: String,
    },
    ConfigureThread {
        id: Id,
        mode: Mode,
        model: Option<ModelKey>,
        subagent_models: BTreeSet<ModelKey>,
    },
    SetEffort {
        thread: Id,
        effort: Option<String>,
    },
    Send {
        thread: Id,
        text: String,
        #[serde(default)]
        attachments: Vec<TextAttachment>,
        /// Images staged with [`Command::StageImage`].
        #[serde(default)]
        images: Vec<ImageAttachment>,
    },
    /// Store an image for a later `Send`. Replies with
    /// [`Reply::Image`] describing it.
    StageImage {
        name: String,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    /// The bytes of a stored image, for display.
    ReadImage {
        digest: String,
    },
    /// Read files and folders on the gateway's host for a later `Send` to
    /// `thread`: a relative path is in the conversation's project. A file
    /// becomes a text document or a staged image; a folder becomes its
    /// listing and the text of its files, leaving out what git ignores, in
    /// at most `room` bytes in all. Replies with [`Reply::AttachedPaths`].
    AttachPaths {
        thread: Id,
        paths: Vec<String>,
        room: u32,
    },
    /// Completions for a path being typed in `thread`'s composer. Replies
    /// with [`Reply::PathSuggestions`].
    SuggestPaths {
        thread: Id,
        partial: String,
    },
    CancelRun {
        thread: Id,
    },
    /// Cancel `thread`'s run only if `message` started it: a client that
    /// sent the message stops its own run, never one the conversation
    /// started later. Steering messages do not change which message
    /// started a run.
    CancelRunOf {
        thread: Id,
        message: Id,
    },
    /// Messages in any conversation containing every term of `query`,
    /// newest first; see [`search::search`].
    SearchMessages {
        query: String,
        limit: u32,
    },
    /// Summarize a native conversation's earlier messages now, whatever its
    /// context usage. Replies with the thread; `CancelRun` stops it.
    CompactThread {
        thread: Id,
    },
    /// Like [`Command::CompactThread`], bound to caller-supplied `operation`
    /// so [`Command::CancelRunOf`] cancels only this compaction and never a
    /// subsequent operation on the conversation.
    CompactThreadAs {
        thread: Id,
        operation: Id,
    },
    /// The tools this conversation could use and how each is permitted.
    ListTools {
        thread: Id,
    },
    /// The newest [`ActivityPage`] of the event journal, or the page before
    /// sequence `before`; `limit` events, between one and [`MAX_ACTIVITY`].
    Activity {
        before: Option<u64>,
        limit: u32,
    },
    /// Set one tool's permission. `None` stores Deny: clients from before
    /// unset tools took a default sent it to deny the tool, so it keeps
    /// meaning that. [`Command::ResetToolPermission`] returns a tool to its
    /// default.
    SetToolPermission {
        thread: Id,
        tool: String,
        permission: Option<ToolPermission>,
    },
    /// Choose how often the conversation asks before tool calls the user
    /// has not set (D-21, AUTH-035). Only a trusted client sends it; it
    /// changes no grant and no tool's own setting.
    SetApprovalMode {
        thread: Id,
        mode: ApprovalMode,
    },
    /// Clear the conversation's setting for one tool, so it takes its
    /// default (`ToolOffer::default`).
    ResetToolPermission {
        thread: Id,
        tool: String,
    },
    SetToolBudget {
        thread: Id,
        budget: ToolBudget,
    },
    /// Atomically update limits only if the saved values still match the review.
    UpdateToolBudget {
        thread: Id,
        budget: ToolBudget,
        expected: ToolBudget,
    },
    /// Answer a pending approval. `digest` must be the one the user was
    /// shown, so a decision applies only to that exact call.
    ResolveApproval {
        thread: Id,
        approval: Id,
        digest: String,
        decision: ApprovalDecision,
    },
    /// Answer a question an agent asked in `thread`.
    AnswerPrompt {
        thread: Id,
        prompt: Id,
        answer: PromptAnswer,
    },
    /// Answer an agent's request for a folder in `thread` (FILE-020).
    AnswerFolderRequest {
        thread: Id,
        request: Id,
        answer: folders::FolderAnswer,
    },
    /// Let agents use a folder outside a project (FILE-030).
    GrantFolder {
        grant: folders::FolderGrantDraft,
    },
    /// Withdraw a folder grant (FILE-031).
    RevokeFolder {
        id: Id,
    },
    /// Explicitly trust or restrict a workspace directory by path (AUTH-039,
    /// D-31). The gateway canonicalizes `path` on its host and records the
    /// decision under that exact canonical path. Only a trusted client or CLI
    /// command may send this (AUTH-004).
    SetWorkspaceTrust {
        path: String,
        trusted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Settle a change an agent asked for in `thread` (APP-022): apply its
    /// proposed values, mark it done or dismiss it. Only a client sends it.
    SettleAppRequest {
        thread: Id,
        request: Id,
        settle: app::Settle,
    },
    /// Create a project whose workspace is `root`, an absolute path (or
    /// one starting with `~`) on the gateway host. With `create`, a folder
    /// that does not exist yet is made, with any missing parents.
    CreateProject {
        name: String,
        /// Sent as text on the wire, as it always was; a path that is not
        /// UTF-8 cannot be encoded.
        root: std::path::PathBuf,
        #[serde(default)]
        create: bool,
    },
    /// The folders inside `path` on the gateway host, or inside the home
    /// folder when `path` is `None`, for a folder picker. Read-only.
    ListFolders {
        path: Option<std::path::PathBuf>,
    },
    /// Make the folder `name`, one path component, inside `parent` on the
    /// gateway host and list it.
    CreateFolder {
        parent: std::path::PathBuf,
        name: String,
    },
    CreateSubagent {
        parent: Id,
        title: String,
        mode: Mode,
        model: ModelKey,
        requested: BTreeSet<Capability>,
    },
    /// Create with enforced profile constraints. A distinct opcode ensures an
    /// older gateway refuses rather than ignoring an optional policy field.
    CreateProfileSubagent {
        parent: Id,
        title: String,
        mode: Mode,
        model: ModelKey,
        requested: BTreeSet<Capability>,
        profile: String,
    },
    /// Start a helper of `parent`, a conversation an agent's run is part
    /// of (RUN-050): it works as that agent or, with `borrow`, as an agent
    /// in that agent's routes (RUN-053). Its mode is the function of the
    /// agent it works as; its model must be one of `parent`'s helper models
    /// and its capabilities are `parent`'s ∩ `requested` ∩ that agent's
    /// ceiling (RUN-051).
    CreateHelper {
        parent: Id,
        title: String,
        model: ModelKey,
        requested: BTreeSet<Capability>,
        borrow: Option<String>,
    },
    /// Start `team` on `parent`: a subagent from the team's coordinator
    /// profile, checked as `CreateProfileSubagent` checks it, that may start
    /// its own subagents only from the team's member profiles.
    StartTeam {
        parent: Id,
        team: String,
        title: String,
        mode: Mode,
        model: ModelKey,
        requested: BTreeSet<Capability>,
    },
    Events {
        after: u64,
    },
    Download {
        url: String,
        name: String,
        sha256: Option<String>,
        #[serde(default)]
        models_directory: bool,
    },
    CancelDownload {
        id: Id,
    },
    /// Pause a running or queued resumable download, keeping partial data on disk.
    PauseDownload {
        id: Id,
    },
    /// Resume a paused download from its saved partial data.
    ResumeDownload {
        id: Id,
    },
    /// Pause all active downloads belonging to a multi-chunk download group.
    PauseDownloadGroup {
        group_id: Id,
    },
    /// Resume all paused downloads belonging to a multi-chunk download group.
    ResumeDownloadGroup {
        group_id: Id,
    },
    /// Cancel all incomplete downloads belonging to a multi-chunk download group.
    CancelDownloadGroup {
        group_id: Id,
    },
    GitStatus {
        project: Id,
    },
    ReadDocument {
        project: Id,
        path: String,
    },
    /// The entries of the folder `path` in a project, empty for its root.
    /// Read-only; a link that leads out of the project is not followed.
    ListFiles {
        project: Id,
        path: String,
    },
    /// How a file in a project differs from the index or, when `staged`, how
    /// the index differs from the last commit. Runs nothing the repository
    /// configures.
    GitDiff {
        project: Id,
        path: String,
        /// What a renamed file was called, to compare it with that.
        from: Option<String>,
        staged: bool,
    },
    /// Render an extension panel, optionally after a press on one of its
    /// elements. Workspace capabilities need `project`.
    OpenPanel {
        extension: String,
        panel: String,
        project: Option<Id>,
        event: Option<extension::UiEvent>,
    },
    /// Run an extension tool as the user, within the extension's grant.
    CallTool {
        extension: String,
        tool: String,
        args: extension::Args,
        project: Option<Id>,
    },
    /// Replace the capabilities the user grants an extension. Only
    /// capabilities its manifest requests can be granted.
    GrantExtension {
        extension: String,
        capabilities: BTreeSet<Capability>,
    },
    EnableExtension {
        extension: String,
        enabled: bool,
    },
    /// Install or update a third-party extension from its `plugin.toml` and
    /// compiled module (user operation). It arrives disabled with nothing
    /// granted; an update is disabled again and keeps only the grants its new
    /// manifest still requests.
    InstallExtension {
        manifest: String,
        #[serde(with = "serde_bytes")]
        module: Vec<u8>,
    },
    /// Remove an installed extension and its stored state (user operation).
    UninstallExtension {
        extension: String,
    },
    /// Install a package an agent prepared (user operation). It arrives
    /// disabled with nothing granted, also when it updates an extension.
    InstallProposal {
        digest: String,
    },
    /// Discard a package an agent prepared, and its files.
    DismissProposal {
        digest: String,
    },
    Shutdown,
    /// Stop admitting new work while letting active runs and downloads finish.
    Drain,
    /// Reopen admission after a graceful [`Command::Drain`] before shutdown commits.
    CancelDrain,
    GatewayStatus,
    /// Hand the gateway a vault broker pairing minted by a trusted client.
    PairBroker {
        pairing: BrokerPairing,
    },
    /// Connect an enabled messenger the user disconnected (user operation).
    ConnectMessenger {
        name: String,
    },
    /// Disconnect a messenger; it stays stopped until the user connects it.
    DisconnectMessenger {
        name: String,
    },
    /// Send [`messengers::TEST_MESSAGE`] to a destination `send_message`
    /// could post to: an enabled webhook by its name, or an allowed chat of
    /// a connected messenger as `name/chat` (user operation).
    SendTestMessage {
        destination: String,
    },
    /// Start an enabled MCP server and list its tools (user operation).
    ConnectMcpServer {
        name: String,
    },
    /// Stop an MCP server; it stays stopped until the user connects it again.
    DisconnectMcpServer {
        name: String,
    },
    /// List skills installed in the gateway's profile.
    Skills,
    /// The agent profiles in the gateway's profile directory.
    AgentProfiles,
    /// The agent teams in the gateway's team directory.
    AgentTeams,
    /// The agents in the gateway's `agents` directory, summarized, with the
    /// files that could not be used (AGT-003).
    Agents,
    /// One agent's full definition and digest.
    Agent {
        id: String,
    },
    /// Create or update an agent file. `expected_digest` is absent only for a
    /// new agent and names the version the user opened otherwise; a stale
    /// one fails with a conflict (AGT-005). Disabling an agent is an update.
    SaveAgent {
        draft: AgentDraft,
        expected_digest: Option<String>,
    },
    /// The project's `SOUL.md` and `IDENTITY.md` as a proposed personality
    /// for its default agent, which the user reviews and saves with
    /// `SaveAgent` (AGT-024).
    PersonalityProposal {
        project: Id,
    },
    /// Delete an agent file, if it is still the version the user opened.
    /// Refused while the agent is staffed on a project.
    DeleteAgent {
        id: String,
        expected_digest: String,
    },
    /// Start a conversation with an agent on a project it is staffed on and
    /// is not disabled (AGT-031, AGT-007). Its grant, tool settings and run
    /// budget are the staffing's, within the agent's ceiling.
    StartAgentConversation {
        project: Id,
        agent: String,
        title: String,
    },
    /// Staff an agent on a project, or change its staffing there.
    /// `expected` is the record the user opened, absent only for a new one;
    /// a stale one fails with a conflict. Setting `default` makes this the
    /// project's only default; the first agent staffed on a project is its
    /// default whatever `default` says.
    SetStaffing {
        staffing: Staffing,
        expected: Option<Staffing>,
    },
    /// Remove an agent's staffing on a project, if it is still the record the
    /// user opened. The default can be removed only as the project's last.
    RemoveStaffing {
        expected: Staffing,
    },
    /// Create or update a profile file. `expected_digest` is absent only for a
    /// new file and prevents overwriting a profile changed since the user read it.
    SaveAgentProfile {
        draft: AgentProfileDraft,
        expected_digest: Option<String>,
    },
    /// Create or update a team file with the same optimistic-concurrency guard.
    SaveAgentTeam {
        draft: AgentTeamDraft,
        expected_digest: Option<String>,
    },
    /// What moving profiles, teams and conversations without an agent over
    /// to agents would do now (AGT-080 – AGT-083), for the user to review.
    MigrationPlan,
    /// Apply the migration plan the user reviewed, named by its digest; a
    /// plan changed since fails with a conflict. Profile and team files stay.
    ApplyMigration {
        digest: String,
    },
    /// Remove the migrated profile and team files a reviewed plan lists,
    /// named by its digest (AGT-083).
    ConfirmMigration {
        digest: String,
    },
    /// The full `SKILL.md` of one skill, for review.
    ReadSkill {
        name: String,
    },
    /// Approve a skill, or withdraw approval (user operation). Enabling
    /// requires the `digest` of the text the user reviewed; it fails with
    /// `Changed` if `SKILL.md` no longer matches it.
    SetSkillEnabled {
        name: String,
        enabled: bool,
        #[serde(default)]
        digest: Option<String>,
    },
    /// List the skills in a project's `.agent206/skills` directory, with
    /// their approval for that project.
    ProjectSkills {
        project: Id,
    },
    /// The full package of one project skill, for review.
    ReadProjectSkill {
        project: Id,
        name: String,
    },
    /// Approve a project skill for conversations in that project, or
    /// withdraw approval (user operation). Like [`Command::SetSkillEnabled`],
    /// enabling requires the reviewed `digest`.
    SetProjectSkillEnabled {
        project: Id,
        name: String,
        enabled: bool,
        #[serde(default)]
        digest: Option<String>,
    },
    /// Send `text` (or, for a heartbeat check, `HEARTBEAT.md`) to `thread`
    /// on `schedule`. The job is enabled.
    ScheduleJob {
        name: String,
        thread: Id,
        /// The message; empty for a heartbeat check.
        text: String,
        schedule: Schedule,
        #[serde(default)]
        kind: JobKind,
    },
    /// Pause or resume a job; resuming computes its next time from now.
    SetJobEnabled {
        id: Id,
        enabled: bool,
    },
    RemoveJob {
        id: Id,
    },
    /// Run a job now, whatever its schedule.
    RunJob {
        id: Id,
    },
    /// Also post each run's reply to a messenger destination, one of
    /// [`messengers::post_destinations`], or stop with `None` (user
    /// operation). The destination must still be enabled, and a chat's
    /// messenger connected, when a run posts.
    SetJobDelivery {
        id: Id,
        to: Option<String>,
    },
    /// A job's latest runs, newest first: up to
    /// [`schedule::MAX_JOB_RUNS`], kept while the job exists.
    JobRuns {
        id: Id,
    },
    /// Add a message to `thread`'s running native run. The run reads it
    /// before its next model request, after any tool calls in progress, and
    /// continues instead of ending while one waits. Refused when no native
    /// run is taking messages; send it with `Send` then.
    Steer {
        thread: Id,
        text: String,
    },
    /// Hold `thread`'s running native run, and its subagents' runs, before
    /// their next model round. A round in progress, with its tool calls and
    /// approvals, finishes first. Refused when no native run is going.
    PauseRun {
        thread: Id,
    },
    /// Let a paused conversation's runs continue. Refused when it is not
    /// paused.
    ResumeRun {
        thread: Id,
    },
    /// Create or update a project goal. Updates require its current revision.
    SaveGoal {
        draft: GoalDraft,
        expected_revision: Option<u64>,
    },
    /// Create or update a project work item. Updates require its current revision.
    SaveWorkItem {
        draft: WorkItemDraft,
        expected_revision: Option<u64>,
    },
    /// Start an assigned work item under its project's coordinator conversation.
    StartWorkItem {
        item: Id,
    },
    /// A page of a project's tickets (TKT-092).
    Tickets {
        query: TicketQuery,
    },
    /// One ticket with its children's statuses and latest history.
    Ticket {
        id: Id,
    },
    /// A page of a ticket's history, newest first, before entry `before`.
    TicketHistory {
        id: Id,
        before: Option<u64>,
        limit: u32,
    },
    /// Everyone who has held a ticket, in order (TKT-093).
    TicketTrail {
        id: Id,
    },
    /// An agent's tickets grouped as its queue page shows them (TKT-095).
    AgentQueue {
        agent: String,
    },
    /// Open a ticket as the user (TKT-001).
    OpenTicket {
        draft: TicketDraft,
    },
    /// Change a ticket as the user. `expected_revision` names the revision
    /// the user read; a stale one fails with a conflict. A comment needs none.
    ChangeTicket {
        id: Id,
        expected_revision: Option<u64>,
        change: TicketChange,
    },
    /// A page of the triggers of `project`, or of every trigger when unset
    /// (TRG-092), oldest first, after `after` (a previous page's `next`).
    Triggers {
        project: Option<Id>,
        #[serde(default)]
        after: Option<triggers::TriggerCursor>,
    },
    /// Add a trigger as the user (TRG-001).
    AddTrigger {
        draft: triggers::TriggerDraft,
    },
    /// Replace a trigger's definition; `expected_revision` names the
    /// revision the user read. Its history and enabled state stay.
    EditTrigger {
        id: Id,
        expected_revision: u64,
        draft: triggers::TriggerDraft,
    },
    /// Enable or disable a trigger. Enabling one starts its schedule from now.
    SetTriggerEnabled {
        id: Id,
        enabled: bool,
    },
    /// Fire a trigger now, leaving its schedule as it is.
    FireTrigger {
        id: Id,
    },
    /// Remove a trigger and its history; what it made stays.
    RemoveTrigger {
        id: Id,
    },
    /// A trigger's latest firings, newest first (TRG-090).
    TriggerFirings {
        id: Id,
    },
    /// Every ticket watcher (TKT-080).
    Watchers,
    /// Add a ticket watcher. Only the user does (TKT-082).
    AddWatcher {
        draft: watchers::WatcherDraft,
    },
    /// Remove a ticket watcher; what it posted stays in ticket history.
    RemoveWatcher {
        id: Id,
    },
    /// Every decision graph, or `owner`'s (GRF-060).
    Graphs {
        #[serde(default)]
        owner: Option<graphs::GraphOwner>,
    },
    /// One graph with its latest runs (GRF-060).
    Graph {
        owner: graphs::GraphOwner,
        name: String,
    },
    /// Save a graph for `owner` as the user, through the checks a model's
    /// save meets, over whatever has its name (GRF-002, GRF-011).
    SaveGraph {
        owner: graphs::GraphOwner,
        draft: graphs::GraphDraft,
    },
    /// Save a graph only if it `replaces` what its editor saw. A distinct
    /// opcode ensures an older gateway refuses rather than saving over
    /// whatever is there.
    SaveGraphOver {
        owner: graphs::GraphOwner,
        draft: graphs::GraphDraft,
        replaces: graphs::Replaces,
    },
    /// Enable or disable a graph; only the user does (GRF-012).
    SetGraphEnabled {
        owner: graphs::GraphOwner,
        name: String,
        enabled: bool,
    },
    /// Delete a graph and its runs (GRF-012).
    DeleteGraph {
        owner: graphs::GraphOwner,
        name: String,
    },
    /// The gateways paired with this one (FED-001).
    Peers,
    /// Pair with another gateway: record `key` (an OpenSSH `ssh-ed25519`
    /// line) under `name`. `fingerprint` is the one the user confirmed with
    /// the other side; a pairing whose key has another is refused. Only the
    /// user pairs (FED-001).
    PairPeer {
        name: String,
        key: String,
        fingerprint: String,
    },
    /// Remove a pairing (FED-003).
    UnpairPeer {
        name: String,
    },
    /// Update user-managed metadata annotations (and optional title) on a
    /// conversation (GW-009).
    UpdateThreadAnnotations {
        thread: Id,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        archived: Option<bool>,
        #[serde(default)]
        starred: Option<bool>,
        #[serde(default)]
        tags: Option<Vec<String>>,
        #[serde(default)]
        group_id: Clearable<String>,
    },
    /// Permanently delete a conversation (GW-009). User-only; refused while
    /// the conversation has an active run (`Running` or `Cancelling`).
    DeleteThread {
        thread: Id,
    },
    /// Cursor-paginated listing of lightweight thread metadata without full
    /// message transcripts (GW-008, GW-009).
    ListThreads {
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        limit: u32,
        #[serde(default)]
        filter: ThreadListFilter,
    },
    /// Fork an existing conversation into a new thread copying messages up to
    /// `up_to_message` (inclusive, or full transcript if `None`), leaving the
    /// source conversation untouched (RUN-002, RUN-005).
    ///
    /// `mode` replaces the source's mode when set (never an agent-only one),
    /// and `cwd` records ACP working-directory metadata on the new thread; it
    /// never confers filesystem or project access.
    ForkThread {
        source: Id,
        #[serde(default)]
        up_to_message: Option<Id>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<Mode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// Subscribe to server-pushed gateway events starting after cursor `since`
    /// (GW-008).
    Subscribe {
        since: u64,
    },
    /// Stop an active server-push event subscription on this connection (GW-008).
    Unsubscribe {
        subscription: Id,
    },
}
impl Command {
    /// A stable operation name for logs and diagnostics; never includes arguments.
    pub fn name(&self) -> &'static str {
        match self {
            Self::SetBackend { .. } => "set_backend",
            Self::SetAcpAgent { .. } => "set_acp_agent",
            Self::StartJoshua { .. } => "start_joshua",
            Self::StopJoshua => "stop_joshua",
            Self::JoshuaStatus => "joshua_status",
            Self::SaveJoshuaInstance { .. } => "save_joshua_instance",
            Self::DeleteJoshuaInstance { .. } => "delete_joshua_instance",
            Self::StartJoshuaInstance { .. } => "start_joshua_instance",
            Self::StopJoshuaInstance { .. } => "stop_joshua_instance",
            Self::RestartJoshuaInstance { .. } => "restart_joshua_instance",
            Self::RefreshJoshuaInstance { .. } => "refresh_joshua_instance",
            Self::InstallJoshua { .. } => "install_joshua",
            Self::LoadJoshuaModel { .. } => "load_joshua_model",
            Self::UnloadJoshuaModel { .. } => "unload_joshua_model",
            Self::DeleteJoshuaModel { .. } => "delete_joshua_model",
            Self::JoshuaOptions => "joshua_options",
            Self::DetectCodingAgent { .. } => "detect_coding_agent",
            Self::StartBackendLogin { .. } => "start_backend_login",
            Self::BackendLoginStatus { .. } => "backend_login_status",
            Self::SendBackendLoginInput { .. } => "send_backend_login_input",
            Self::CancelBackendLogin { .. } => "cancel_backend_login",
            Self::SearchModelHub { .. } => "search_model_hub",
            Self::ListHubModelFiles { .. } => "list_hub_model_files",
            Self::DownloadHubModel { .. } => "download_hub_model",
            Self::ListOpenFaceMirrors => "list_openface_mirrors",
            Self::SearchModelSource { .. } => "search_model_source",
            Self::ListModelSourceFiles { .. } => "list_model_source_files",
            Self::DownloadModelFiles { .. } => "download_model_files",
            Self::Snapshot => "snapshot",
            Self::SaveSettings(..) => "save_settings",
            Self::PreviewImport { .. } => "preview_import",
            Self::PreviewSourceImport { .. } => "preview_source_import",
            Self::ApplyImport { .. } => "apply_import",
            Self::RefreshCatalog { .. } => "refresh_catalog",
            Self::CreateThread { .. } => "create_thread",
            Self::SetAcpCwd { .. } => "set_acp_cwd",
            Self::SetSubagentModel { .. } => "set_subagent_model",
            Self::RenameThread { .. } => "rename_thread",
            Self::ConfigureThread { .. } => "configure_thread",
            Self::SetEffort { .. } => "set_effort",
            Self::Send { .. } => "send",
            Self::StageImage { .. } => "stage_image",
            Self::ReadImage { .. } => "read_image",
            Self::AttachPaths { .. } => "attach_paths",
            Self::SuggestPaths { .. } => "suggest_paths",
            Self::CancelRun { .. } => "cancel_run",
            Self::CancelRunOf { .. } => "cancel_run_of",
            Self::SearchMessages { .. } => "search_messages",
            Self::Activity { .. } => "activity",
            Self::CompactThread { .. } => "compact_thread",
            Self::CompactThreadAs { .. } => "compact_thread_as",
            Self::ListTools { .. } => "list_tools",
            Self::SetToolPermission { .. } => "set_tool_permission",
            Self::SetApprovalMode { .. } => "set_approval_mode",
            Self::ResetToolPermission { .. } => "reset_tool_permission",
            Self::SetToolBudget { .. } => "set_tool_budget",
            Self::UpdateToolBudget { .. } => "update_tool_budget",
            Self::ResolveApproval { .. } => "resolve_approval",
            Self::AnswerPrompt { .. } => "answer_prompt",
            Self::AnswerFolderRequest { .. } => "answer_folder_request",
            Self::GrantFolder { .. } => "grant_folder",
            Self::RevokeFolder { .. } => "revoke_folder",
            Self::SetWorkspaceTrust { .. } => "set_workspace_trust",
            Self::SettleAppRequest { .. } => "settle_app_request",
            Self::CreateProject { .. } => "create_project",
            Self::ListFolders { .. } => "list_folders",
            Self::CreateFolder { .. } => "create_folder",
            Self::CreateSubagent { .. } => "create_subagent",
            Self::CreateProfileSubagent { .. } => "create_profile_subagent",
            Self::CreateHelper { .. } => "create_helper",
            Self::StartTeam { .. } => "start_team",
            Self::Events { .. } => "events",
            Self::Download { .. } => "download",
            Self::CancelDownload { .. } => "cancel_download",
            Self::PauseDownload { .. } => "pause_download",
            Self::ResumeDownload { .. } => "resume_download",
            Self::PauseDownloadGroup { .. } => "pause_download_group",
            Self::ResumeDownloadGroup { .. } => "resume_download_group",
            Self::CancelDownloadGroup { .. } => "cancel_download_group",
            Self::GitStatus { .. } => "git_status",
            Self::ReadDocument { .. } => "read_document",
            Self::ListFiles { .. } => "list_files",
            Self::GitDiff { .. } => "git_diff",
            Self::OpenPanel { .. } => "open_panel",
            Self::CallTool { .. } => "call_tool",
            Self::GrantExtension { .. } => "grant_extension",
            Self::EnableExtension { .. } => "enable_extension",
            Self::InstallExtension { .. } => "install_extension",
            Self::UninstallExtension { .. } => "uninstall_extension",
            Self::InstallProposal { .. } => "install_proposal",
            Self::DismissProposal { .. } => "dismiss_proposal",
            Self::Shutdown => "shutdown",
            Self::Drain => "drain",
            Self::CancelDrain => "cancel_drain",
            Self::GatewayStatus => "gateway_status",
            Self::PairBroker { .. } => "pair_broker",
            Self::ConnectMessenger { .. } => "connect_messenger",
            Self::DisconnectMessenger { .. } => "disconnect_messenger",
            Self::SendTestMessage { .. } => "send_test_message",
            Self::ConnectMcpServer { .. } => "connect_mcp_server",
            Self::DisconnectMcpServer { .. } => "disconnect_mcp_server",
            Self::Skills => "skills",
            Self::AgentProfiles => "agent_profiles",
            Self::AgentTeams => "agent_teams",
            Self::Agents => "agents",
            Self::Agent { .. } => "agent",
            Self::SaveAgent { .. } => "save_agent",
            Self::DeleteAgent { .. } => "delete_agent",
            Self::PersonalityProposal { .. } => "personality_proposal",
            Self::StartAgentConversation { .. } => "start_agent_conversation",
            Self::SetStaffing { .. } => "set_staffing",
            Self::RemoveStaffing { .. } => "remove_staffing",
            Self::SaveAgentProfile { .. } => "save_agent_profile",
            Self::SaveAgentTeam { .. } => "save_agent_team",
            Self::MigrationPlan => "migration_plan",
            Self::ApplyMigration { .. } => "apply_migration",
            Self::ConfirmMigration { .. } => "confirm_migration",
            Self::ReadSkill { .. } => "read_skill",
            Self::SetSkillEnabled { .. } => "set_skill_enabled",
            Self::ProjectSkills { .. } => "project_skills",
            Self::ReadProjectSkill { .. } => "read_project_skill",
            Self::SetProjectSkillEnabled { .. } => "set_project_skill_enabled",
            Self::ScheduleJob { .. } => "schedule_job",
            Self::SetJobEnabled { .. } => "set_job_enabled",
            Self::RemoveJob { .. } => "remove_job",
            Self::RunJob { .. } => "run_job",
            Self::JobRuns { .. } => "job_runs",
            Self::SetJobDelivery { .. } => "set_job_delivery",
            Self::Steer { .. } => "steer",
            Self::PauseRun { .. } => "pause_run",
            Self::ResumeRun { .. } => "resume_run",
            Self::SaveGoal { .. } => "save_goal",
            Self::SaveWorkItem { .. } => "save_work_item",
            Self::StartWorkItem { .. } => "start_work_item",
            Self::Tickets { .. } => "tickets",
            Self::Ticket { .. } => "ticket",
            Self::TicketHistory { .. } => "ticket_history",
            Self::TicketTrail { .. } => "ticket_trail",
            Self::AgentQueue { .. } => "agent_queue",
            Self::OpenTicket { .. } => "open_ticket",
            Self::ChangeTicket { .. } => "change_ticket",
            Self::Triggers { .. } => "triggers",
            Self::AddTrigger { .. } => "add_trigger",
            Self::EditTrigger { .. } => "edit_trigger",
            Self::SetTriggerEnabled { .. } => "set_trigger_enabled",
            Self::FireTrigger { .. } => "fire_trigger",
            Self::RemoveTrigger { .. } => "remove_trigger",
            Self::TriggerFirings { .. } => "trigger_firings",
            Self::Watchers => "watchers",
            Self::AddWatcher { .. } => "add_watcher",
            Self::RemoveWatcher { .. } => "remove_watcher",
            Self::Graphs { .. } => "graphs",
            Self::Graph { .. } => "graph",
            Self::SaveGraph { .. } => "save_graph",
            Self::SaveGraphOver { .. } => "save_graph_over",
            Self::SetGraphEnabled { .. } => "set_graph_enabled",
            Self::DeleteGraph { .. } => "delete_graph",
            Self::Peers => "peers",
            Self::PairPeer { .. } => "pair_peer",
            Self::UnpairPeer { .. } => "unpair_peer",
            Self::UpdateThreadAnnotations { .. } => "update_thread_annotations",
            Self::DeleteThread { .. } => "delete_thread",
            Self::ListThreads { .. } => "list_threads",
            Self::ForkThread { .. } => "fork_thread",
            Self::Subscribe { .. } => "subscribe",
            Self::Unsubscribe { .. } => "unsubscribe",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Reply {
    Snapshot(Box<Snapshot>),
    Thread(Box<Thread>),
    Project(Project),
    Catalog(Catalog),
    Events(Vec<Event>),
    Download(Download),
    Text(String),
    Panel(extension::View),
    Ok,
    /// Wire-compatible with the earlier `Error { message }` variant.
    Error(ErrorReport),
    Gateway(GatewayInfo),
    Skills(Vec<SkillSummary>),
    AgentProfiles(AgentProfiles),
    AgentTeams(AgentTeams),
    Agents(Agents),
    Agent(Box<Agent>),
    PersonalityProposal(Box<PersonalityProposal>),
    Migration(Box<migration::MigrationPlan>),
    ImportPreview(Box<imports::Review>),
    ImportApplied(Box<imports::Applied>),
    Skill(SkillText),
    Tools(ToolList),
    Messages(Vec<MessageHit>),
    Activity(ActivityPage),
    Extension(Box<PluginSummary>),
    Job(Box<Job>),
    Image(ImageAttachment),
    ImageData(#[serde(with = "serde_bytes")] Vec<u8>),
    AttachedPaths(AttachedPaths),
    PathSuggestions(Vec<PathSuggestion>),
    JobRuns(Vec<JobRun>),
    Goal(Goal),
    WorkItem(Box<WorkItem>),
    Tickets(TicketPage),
    Ticket(Box<TicketView>),
    Triggers(triggers::TriggerPage),
    Trigger(Box<triggers::Trigger>),
    TriggerFirings(Vec<triggers::Firing>),
    Watchers(Vec<watchers::Watcher>),
    Watcher(Box<watchers::Watcher>),
    TicketHistory(TicketHistory),
    TicketTrail(TicketTrail),
    AgentQueue(Box<AgentQueue>),
    JoshuaInstance(Box<JoshuaInstanceState>),
    JoshuaOptions(Box<JoshuaOptionCatalog>),
    DetectedCodingAgent(DetectedCodingAgent),
    BackendLogin(BackendLoginState),
    HubModels(Vec<HubModelSummary>),
    HubFiles(Vec<HubGgufFile>),
    OpenFaceMirrors(Vec<OpenFaceMirror>),
    Peers(Vec<peers::Peer>),
    Peer(Box<peers::Peer>),
    Graphs(Vec<graphs::GraphSummary>),
    Graph(Box<graphs::GraphDetail>),
    Folders(browse::FolderListing),
    Files(Vec<files::DirEntry>),
    Diff(files::GitDiff),
    /// Cursor-paginated lightweight thread metadata (GW-008, GW-009).
    ThreadPage(ThreadPage),
    /// Initial acknowledgement for [`Command::Subscribe`] with any replay
    /// catch-up events since the requested cursor (GW-008).
    Subscribed {
        subscription: Id,
        last_event: u64,
        replay: Vec<Event>,
    },
    /// Requested subscription cursor is outside the gateway's replay window;
    /// fetch a fresh snapshot and resubscribe from `last_event` (GW-008).
    ResyncRequired {
        last_event: u64,
        earliest_available: u64,
    },
    /// Live event pushed to an active subscription (GW-008).
    EventPush(Event),
    /// Active subscription lagged behind the broadcast buffer and must resync
    /// from a fresh snapshot (GW-008).
    SubscriptionResync {
        last_event: u64,
    },
}
impl Reply {
    /// Separate a gateway-reported failure from a successful reply.
    pub fn into_result(self) -> Result<Reply, ErrorReport> {
        match self {
            Reply::Error(report) => Err(report),
            reply => Ok(reply),
        }
    }
}

/// Facts reported by the gateway process itself, never inferred from a socket file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayInfo {
    pub pid: u32,
    pub version: String,
    pub protocol: u16,
    pub uptime_seconds: u64,
    pub data_dir: String,
    pub active_runs: usize,
    pub active_downloads: usize,
    #[serde(default)]
    pub accepting_work: Option<bool>,
    /// Whether the gateway holds a vault pairing. It is void once the vault
    /// locks, which only the broker knows; `None` from older gateways.
    #[serde(default)]
    pub vault_paired: Option<bool>,
    /// Unset tools take a default and `ResetToolPermission` returns a tool
    /// to it. False from older gateways, which deny unset tools, have no
    /// `ResetToolPermission` and clear a setting with
    /// `SetToolPermission { permission: None }`.
    #[serde(default)]
    pub tool_defaults: bool,
    /// Compile-time build identifier of the running gateway process.
    /// `None` when reported by an older gateway.
    #[serde(default)]
    pub build: Option<String>,
    /// In-flight background turns and outbound deliveries (scheduled jobs and
    /// messenger replies) that a graceful restart must wait for.
    #[serde(default)]
    pub active_background: usize,
    /// The gateway's own id, made once for its data directory (GW-024).
    /// Links carry it so they never open on another gateway that took over
    /// the name. `None` from older gateways, or when it could not be saved.
    #[serde(default)]
    pub identity: Option<Id>,
    /// Whether this gateway supports multi-source model browsing (OpenFace
    /// mirrors, `SearchModelSource`, `ListModelSourceFiles`), multi-part
    /// `DownloadModelFiles`, and `PauseDownload`/`ResumeDownload`/group
    /// controls. `false` when reported by older gateways that predate them.
    #[serde(default)]
    pub model_sources: bool,
    /// Whether the running gateway's executable on disk has been replaced or
    /// removed since this process started (for example after rebuilding or
    /// upgrading `agent206` while the daemon remained running). `false` from
    /// older gateways that do not report it.
    #[serde(default)]
    pub executable_replaced: bool,
    /// Whether it tells its events to clients that subscribe (GW-008). `false`
    /// from older gateways, which must not be asked: one that does not know
    /// the command closes the connection.
    #[serde(default)]
    pub pushes: bool,
}
impl GatewayInfo {
    /// Whether this gateway is running a different build than `client_build`,
    /// including an older gateway that did not report a build identifier.
    pub fn is_outdated(&self, client_build: &str) -> bool {
        self.build.as_deref() != Some(client_build)
    }
    /// Whether this gateway should be restarted: either it is running a
    /// different build than `client_build`, or its executable on disk was
    /// replaced or removed since it started.
    pub fn needs_restart(&self, client_build: &str) -> bool {
        self.is_outdated(client_build) || self.executable_replaced
    }
    /// Number of active background runs, downloads, and deliveries in flight.
    pub fn active_work(&self) -> usize {
        self.active_runs
            .saturating_add(self.active_downloads)
            .saturating_add(self.active_background)
    }
}

/// Quote `arg` for a POSIX shell when it contains whitespace or metacharacters.
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:@+=".contains(&b))
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// Build the `agent206` CLI prefix targeting a specific data directory,
/// gateway name, or remote endpoint.
pub fn cli_command_prefix(
    data_dir: Option<&std::path::Path>,
    gateway: Option<&str>,
    remote: Option<&str>,
) -> String {
    let mut prefix = String::from("agent206");
    if let Some(dir) = data_dir {
        prefix.push_str(" --data-dir=");
        prefix.push_str(&shell_quote(&dir.to_string_lossy()));
    }
    if let Some(name) = gateway {
        prefix.push_str(" --gateway=");
        prefix.push_str(&shell_quote(name));
    }
    if let Some(endpoint) = remote {
        prefix.push_str(" --remote=");
        prefix.push_str(&shell_quote(endpoint));
    }
    prefix
}

/// Build a targeted `... gateway restart` CLI command for a named local
/// gateway, preserving any non-default data directory. Returns `None` when no
/// gateway name is known or when `data_dir` is relative (so pasting the
/// command in another directory can never target a different profile).
pub fn local_gateway_restart_command(
    gateway: Option<&str>,
    data_dir: Option<&std::path::Path>,
    default_data_dir: Option<&std::path::Path>,
) -> Option<String> {
    let name = gateway.filter(|name| !name.is_empty())?;
    if data_dir.is_some_and(|dir| !dir.is_absolute()) {
        return None;
    }
    let custom_dir = data_dir.filter(|dir| default_data_dir != Some(*dir));
    Some(format!(
        "{} gateway restart",
        cli_command_prefix(custom_dir, Some(name), None)
    ))
}

/// User control operations live outside the agent command/tool surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GatewayAction {
    Status,
    Start,
    Stop,
    Restart,
    /// Drain new work, wait for active runs and downloads to finish, then restart.
    RestartWhenIdle,
    /// Cancel a pending graceful restart and resume accepting work.
    CancelRestart,
    Reconnect,
}

impl GatewayAction {
    /// A stable operation name for logs and diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Self::Status => "gateway_status",
            Self::Start => "gateway_start",
            Self::Stop => "gateway_stop",
            Self::Restart => "gateway_restart",
            Self::RestartWhenIdle => "gateway_restart_when_idle",
            Self::CancelRestart => "gateway_cancel_restart",
            Self::Reconnect => "gateway_reconnect",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GatewayPhase {
    Running,
    Stopped,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayReport {
    pub target: String,
    pub phase: GatewayPhase,
    pub info: Option<GatewayInfo>,
    /// Flattened failure text, kept for clients that predate `failure`.
    pub error: Option<String>,
    #[serde(default)]
    pub failure: Option<ErrorReport>,
    /// A graceful restart is waiting for active background work to finish.
    #[serde(default)]
    pub pending_restart: bool,
}
impl GatewayReport {
    pub fn new(
        target: String,
        phase: GatewayPhase,
        info: Option<GatewayInfo>,
        failure: Option<ErrorReport>,
    ) -> Self {
        Self {
            target,
            phase,
            info,
            error: failure.as_ref().map(ErrorReport::detail),
            failure,
            pending_restart: false,
        }
    }
    pub fn with_pending_restart(mut self, pending_restart: bool) -> Self {
        self.pending_restart = pending_restart;
        self
    }
    /// The structured failure, or one recovered from legacy text.
    pub fn failure_report(&self) -> Option<ErrorReport> {
        legacy_failure(&self.failure, &self.error)
    }
}
fn legacy_failure(failure: &Option<ErrorReport>, text: &Option<String>) -> Option<ErrorReport> {
    failure.clone().or_else(|| {
        text.as_ref()
            .map(|message| ErrorReport::new(ErrorKind::Other, message.clone()))
    })
}

/// Where a client finds its gateway. Saved by first-time setup as human-editable
/// TOML; no client connects (or launches a local gateway) until one is chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GatewayTarget {
    /// A gateway on this computer, launched on demand with this profile.
    Local,
    /// An installed `agent206` reached with OpenSSH: `ssh://[user@]host[:port]`.
    Ssh { endpoint: String },
}
impl GatewayTarget {
    /// The `--remote` endpoint for transports, or `None` for a local gateway.
    pub fn remote(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Ssh { endpoint } => Some(endpoint),
        }
    }
}

/// A client profile's gateways (GW-020): the default one, `target`, and
/// any number of others, each by its name. Every client command reaches
/// exactly one of them (GW-021).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayConnection {
    /// The default gateway.
    pub target: GatewayTarget,
    /// The default gateway's name; [`DEFAULT_GATEWAY_NAME`] when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The profile's other gateways, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gateways: BTreeMap<String, GatewayTarget>,
}

/// The default gateway's name in a profile that names none.
pub const DEFAULT_GATEWAY_NAME: &str = "default";
/// Longest gateway name.
pub const MAX_GATEWAY_NAME: usize = 64;

/// Whether `name` can name a gateway: 1–64 lower-case ASCII letters, digits,
/// `-` or `_`, so it fits a route and a command line unquoted.
pub fn valid_gateway_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_GATEWAY_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

impl GatewayConnection {
    /// A profile with one gateway, the default.
    pub fn new(target: GatewayTarget) -> Self {
        Self {
            target,
            name: None,
            gateways: BTreeMap::new(),
        }
    }
    /// The default gateway's name.
    pub fn default_name(&self) -> &str {
        self.name.as_deref().unwrap_or(DEFAULT_GATEWAY_NAME)
    }
    /// The gateway called `name`, the default included.
    pub fn named(&self, name: &str) -> Option<&GatewayTarget> {
        if name == self.default_name() {
            Some(&self.target)
        } else {
            self.gateways.get(name)
        }
    }
    /// Every gateway, the default first, then the others by name.
    pub fn all(&self) -> impl Iterator<Item = (&str, &GatewayTarget)> {
        std::iter::once((self.default_name(), &self.target)).chain(
            self.gateways
                .iter()
                .map(|(name, target)| (name.as_str(), target)),
        )
    }
}

/// An SSH host key offered during setup. Only the fingerprint is shown to the user;
/// `entry` is the known_hosts line recorded once they confirm it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKey {
    pub algorithm: String,
    pub fingerprint: String,
    pub entry: String,
}

/// The outcome of checking an SSH gateway during setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GatewayProbe {
    /// The host key is trusted and the remote reports this `agent206 --version`.
    Reachable { version: String },
    /// The host is not in known_hosts; it offers these keys for the user to verify.
    Unverified { keys: Vec<HostKey> },
}

/// A client's gateway setup request to the web bridge, which runs SSH and owns
/// known_hosts on the browser's behalf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetupRequest {
    Status,
    /// Check an SSH endpoint with strict host key checking.
    Probe {
        endpoint: String,
    },
    /// Trust the key with this fingerprint, if the host still offers it, then check again.
    Trust {
        endpoint: String,
        fingerprint: String,
    },
    /// Verify, save and switch to a gateway.
    Save {
        target: GatewayTarget,
    },
}

/// What a client needs to show gateway setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupStatus {
    /// The gateway this client is using now: the saved one, or `--remote`.
    /// Setup saved by another client takes effect when this one restarts.
    pub active: Option<GatewayTarget>,
    /// True when `active` came from `--remote` rather than the saved setup.
    pub pinned: bool,
    /// Why no gateway is active, such as a damaged saved setup.
    pub problem: Option<ErrorReport>,
}
impl SetupStatus {
    /// True until this client has a gateway to use.
    pub fn required(&self) -> bool {
        self.active.is_none()
    }
}

/// Signing in to a web server opened to other devices. The vault broker checks
/// codes against the vault's enrolled authenticator; a loopback server signs
/// browsers in with its one-time link instead.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignInRequest {
    /// Which sign-in this server offers. Needs no session.
    Methods,
    Totp {
        code: String,
    },
    /// End the session presenting this request.
    SignOut,
}
impl std::fmt::Debug for SignInRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Methods => f.write_str("Methods"),
            Self::Totp { .. } => f.write_str("Totp { code: [REDACTED] }"),
            Self::SignOut => f.write_str("SignOut"),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignInReply {
    /// `totp` is true when browsers sign in with an authenticator code.
    Methods {
        totp: bool,
    },
    /// The bearer for this browser's session on this server.
    SignedIn {
        session: String,
    },
    SignedOut,
    Error(ErrorReport),
}
impl std::fmt::Debug for SignInReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Methods { totp } => f.debug_struct("Methods").field("totp", totp).finish(),
            Self::SignedIn { .. } => f.write_str("SignedIn { session: [REDACTED] }"),
            Self::SignedOut => f.write_str("SignedOut"),
            Self::Error(report) => f.debug_tuple("Error").field(report).finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetupReply {
    Status(SetupStatus),
    Probe(GatewayProbe),
    Saved,
    Error(ErrorReport),
}

/// The web client's view of the vault on the bridge's computer. Unlocking,
/// creating and enrolling need the vault password or an enrollment key, which
/// never pass through a browser, so only reading and locking are offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VaultRequest {
    Status,
    Lock,
}

/// What the vault broker reports; `None` is unknown (locked, or no broker).
/// A stopped broker holds no unlocked vault, so its vault reads as locked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultState {
    pub broker_running: bool,
    pub exists: bool,
    pub unlocked: bool,
    pub totp_enrolled: Option<bool>,
    pub agent_access: Option<bool>,
    /// Whether the broker holds a gateway pairing for this unlock; unknown
    /// while locked or from an older bridge.
    #[serde(default)]
    pub gateway_paired: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VaultReply {
    State(VaultState),
    /// The vault is locked. Reading its state afterwards may still fail;
    /// that failure is reported beside the lock, never instead of it.
    Locked {
        state: Option<VaultState>,
        refresh: Option<ErrorReport>,
    },
    /// The bridge uses a remote gateway, whose vault lives on that host.
    Remote {
        endpoint: String,
    },
    Error(ErrorReport),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_download_is_named_after_its_address() {
        let name = format!("{}.gguf", uuid::Uuid::new_v4().simple());
        for address in [
            format!("https://example.org/models/{name}?download=true"),
            format!(" https://example.org/{name}#part "),
            format!("https://example.org/{name}/"),
        ] {
            assert_eq!(Download::name_in(&address), Some(name.clone()), "{address}");
        }
        assert_eq!(Download::name_in("https://"), None);
        assert_eq!(Download::name_in(""), None);
    }

    #[test]
    fn compaction_request_is_omitted_when_unset_and_round_trips_when_set() {
        #[derive(Serialize)]
        struct LegacyCompaction {
            trigger: CompactionTrigger,
            messages: u32,
            previous: Option<Id>,
            input_tokens: Option<u64>,
            context_limit: Option<u64>,
            usage: Usage,
        }

        let legacy = LegacyCompaction {
            trigger: CompactionTrigger::Manual,
            messages: 3,
            previous: None,
            input_tokens: Some(12),
            context_limit: Some(100),
            usage: Usage {
                input_tokens: Some(12),
                output_tokens: Some(3),
                cost: None,
            },
        };
        let current = Compaction {
            trigger: legacy.trigger,
            messages: legacy.messages,
            previous: legacy.previous,
            input_tokens: legacy.input_tokens,
            context_limit: legacy.context_limit,
            usage: legacy.usage.clone(),
            request: None,
        };
        let legacy_bytes = rmp_serde::to_vec_named(&legacy).unwrap();
        assert_eq!(rmp_serde::to_vec_named(&current).unwrap(), legacy_bytes);
        assert_eq!(
            rmp_serde::from_slice::<Compaction>(&legacy_bytes).unwrap(),
            current
        );

        let current = Compaction {
            request: Some(Id::new_v4()),
            ..current
        };
        let bytes = rmp_serde::to_vec_named(&current).unwrap();
        assert_eq!(
            rmp_serde::from_slice::<Compaction>(&bytes).unwrap(),
            current
        );
    }

    #[test]
    fn usage_totals_sum_what_was_reported_and_count_what_was_not() {
        let n = || (Id::new_v4().as_u128() % 10_000) as u64 + 1;
        let cost = || (Id::new_v4().as_u128() % 1_000) as f64 / 64.0;
        let (a, b, c) = (n(), n(), n());
        let (first, second) = (Id::new_v4(), Id::new_v4());
        let (x, y) = (cost(), cost());
        let mut total = UsageTotal::started();
        total.record(
            first,
            &Usage {
                input_tokens: Some(a),
                output_tokens: Some(b),
                cost: Some(x),
            },
        );
        assert_eq!(total.exact(&total.input_tokens), Some(a));
        // Another provider's cost is kept apart: its units may differ.
        total.record(
            second,
            &Usage {
                input_tokens: None,
                output_tokens: Some(c),
                cost: Some(y),
            },
        );
        assert_eq!(
            total.costs,
            vec![
                ProviderCost {
                    provider: first,
                    cost: Tally {
                        sum: x,
                        unreported: 0,
                        reported: 1
                    }
                },
                ProviderCost {
                    provider: second,
                    cost: Tally {
                        sum: y,
                        unreported: 0,
                        reported: 1
                    }
                },
            ]
        );
        // A sum some report left out is a lower bound, never exact.
        assert_eq!(total.exact(&total.input_tokens), None);
        assert_eq!(total.input_tokens.at_least(), Some(a));
        assert_eq!(total.exact(&total.output_tokens), Some(b + c));
        // So is every sum once a request ended without reporting.
        total.record_incomplete();
        assert_eq!(total.exact(&total.output_tokens), None);
        assert_eq!(total.output_tokens.exact(), Some(b + c));
        assert_eq!((total.reports, total.incomplete), (2, 1));

        // Subagents below a conversation are added; others are not.
        let mut root = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        root.usage_total = total.clone();
        let mut child = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        child.parent = Some(root.id);
        child.usage_total.record(
            first,
            &Usage {
                input_tokens: Some(a),
                output_tokens: Some(b),
                cost: Some(y),
            },
        );
        // A conversation from before totals were kept is never exact.
        let mut grandchild = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        grandchild.parent = Some(child.id);
        grandchild.usage_total.from_start = false;
        assert_eq!(
            grandchild
                .usage_total
                .exact(&grandchild.usage_total.input_tokens),
            None
        );
        let unrelated = {
            let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
            thread.usage_total.record(
                first,
                &Usage {
                    input_tokens: Some(n()),
                    output_tokens: Some(n()),
                    cost: None,
                },
            );
            thread
        };
        let threads = vec![root.clone(), child.clone(), grandchild, unrelated];
        let family = UsageTotal::with_subagents(&threads, root.id);
        assert_eq!(family.reports, 3);
        assert_eq!(family.output_tokens.sum, 2 * b + c);
        assert_eq!(family.costs[0].cost.sum, x + y);
        assert_eq!(family.costs[1].cost.sum, y);
        assert!(!family.from_start);
        let child_only = UsageTotal::with_subagents(&threads, child.id);
        assert_eq!(child_only.reports, 1);
        assert!(!child_only.complete());
    }

    #[test]
    fn a_reported_zero_is_told_from_no_report() {
        let provider = Id::new_v4();
        let usage = |cost| Usage {
            input_tokens: None,
            output_tokens: None,
            cost,
        };
        let mut total = UsageTotal::started();
        total.record(provider, &usage(None));
        assert_eq!(total.costs[0].cost.at_least(), None);
        total.record(provider, &usage(Some(0.0)));
        assert_eq!(total.costs[0].cost.at_least(), Some(0.0));
        assert_eq!(total.input_tokens.at_least(), None);
        // A tally kept before reports were counted still has its sum.
        let sum = (Id::new_v4().as_u128() % 10_000) as u64 + 1;
        let earlier = serde_json::json!({ "sum": sum, "unreported": 1 });
        let earlier: Tally<u64> = serde_json::from_value(earlier).unwrap();
        assert_eq!(earlier.at_least(), Some(sum));
    }

    #[test]
    fn a_conversation_saved_before_usage_totals_opens_as_counted_partway() {
        let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
        thread.usage_total.record(
            Id::new_v4(),
            &Usage {
                input_tokens: Some(Id::new_v4().as_u128() as u64 % 10_000 + 1),
                output_tokens: None,
                cost: None,
            },
        );
        let mut saved = toml::Value::try_from(&thread).unwrap();
        saved.as_table_mut().unwrap().remove("usage_total").unwrap();
        let opened: Thread = saved.try_into().unwrap();
        assert_eq!(opened.id, thread.id);
        assert!(!opened.usage_total.from_start);
        assert_eq!(opened.usage_total.reports, 0);
        assert_eq!(
            opened.usage_total.exact(&opened.usage_total.input_tokens),
            None
        );
    }
    #[test]
    fn profile_creation_is_refused_by_gateways_without_profile_policy() {
        #[derive(Serialize, Deserialize)]
        enum LegacyCommand {
            CreateSubagent {
                parent: Id,
                title: String,
                mode: Mode,
                model: ModelKey,
                requested: BTreeSet<Capability>,
            },
        }
        let parent = Id::new_v4();
        let model = ModelKey {
            provider: Id::new_v4(),
            model: Id::new_v4().to_string(),
        };
        let title = Id::new_v4().to_string();
        let legacy = LegacyCommand::CreateSubagent {
            parent,
            title: title.clone(),
            mode: Mode::Plan,
            model: model.clone(),
            requested: BTreeSet::new(),
        };
        let bytes = rmp_serde::to_vec_named(&legacy).unwrap();
        assert!(
            matches!(rmp_serde::from_slice::<Command>(&bytes).unwrap(), Command::CreateSubagent { parent: found, .. } if found == parent)
        );
        let command = Command::CreateProfileSubagent {
            parent,
            title,
            mode: Mode::Plan,
            model,
            requested: BTreeSet::new(),
            profile: Id::new_v4().to_string(),
        };
        let bytes = rmp_serde::to_vec_named(&command).unwrap();
        assert_eq!(rmp_serde::from_slice::<Command>(&bytes).unwrap(), command);
        assert!(rmp_serde::from_slice::<LegacyCommand>(&bytes).is_err());
    }
    #[test]
    fn settings_saved_before_later_sections_still_load() {
        let mut table: toml::Table = toml::from_str(
            &toml::to_string(&Settings {
                messengers: vec![MessengerConfig::new(
                    format!("m-{}", Id::new_v4().simple()),
                    MessengerKind::Telegram,
                )],
                ..Settings::default()
            })
            .unwrap(),
        )
        .unwrap();
        for section in ["backends", "messengers", "mcp_servers"] {
            table.remove(section);
        }
        let settings: Settings = toml::from_str(&toml::to_string(&table).unwrap()).unwrap();
        assert!(settings.messengers.is_empty() && settings.mcp_servers.is_empty());
    }
    #[test]
    fn delegation_never_increases_authority() {
        use Capability::*;
        let parent = Grant {
            capabilities: [ReadWorkspace, Execute, SpawnAgent].into(),
            models: BTreeSet::new(),
        };
        let requested = Grant {
            capabilities: [ReadWorkspace, Execute, UseSecret, Network].into(),
            models: BTreeSet::new(),
        };
        let effective = parent.attenuate(
            Mode::Plan,
            &requested,
            &[ReadWorkspace, Execute, Network].into(),
        );
        assert_eq!(effective.capabilities, [ReadWorkspace].into());
        assert!(effective.require(UseSecret).is_err());
        assert!(effective.models.is_empty());
    }
    #[test]
    fn error_replies_interoperate_with_the_message_only_format() {
        #[derive(Serialize, Deserialize)]
        enum LegacyReply {
            Error { message: String },
        }
        let message = Uuid::new_v4().to_string();
        let legacy = rmp_serde::to_vec_named(&LegacyReply::Error {
            message: message.clone(),
        })
        .unwrap();
        let Reply::Error(report) = rmp_serde::from_slice(&legacy).unwrap() else {
            panic!("legacy error reply must decode as an error");
        };
        assert_eq!((report.kind, report.message), (ErrorKind::Other, message));

        let current = Reply::Error(
            ErrorReport::new(ErrorKind::NotFound, Uuid::new_v4().to_string())
                .caused_by(ErrorReport::new(ErrorKind::Storage, "cause")),
        );
        let bytes = rmp_serde::to_vec_named(&current).unwrap();
        let LegacyReply::Error { message } = rmp_serde::from_slice(&bytes).unwrap();
        let Reply::Error(report) = &current else {
            unreachable!()
        };
        assert_eq!(message, report.message);
        assert_eq!(rmp_serde::from_slice::<Reply>(&bytes).unwrap(), current);
    }
    #[test]
    fn failed_downloads_stay_readable_by_message_only_clients() {
        #[derive(Serialize, Deserialize)]
        struct LegacyDownload {
            id: Id,
            name: String,
            source: String,
            received: u64,
            total: Option<u64>,
            state: DownloadState,
            error: Option<String>,
            sha256: Option<String>,
        }
        let mut download = Download {
            id: Id::new_v4(),
            name: Uuid::new_v4().to_string(),
            source: Uuid::new_v4().to_string(),
            received: 0,
            total: None,
            state: DownloadState::Failed,
            error: None,
            sha256: None,
            failure: None,
            joshua_instance: None,
            group: None,
            resumable: false,
            transport: DownloadTransport::Http,
            peers: None,
        };
        let report = ErrorReport::new(ErrorKind::Provider, Uuid::new_v4().to_string()).caused_by(
            ErrorReport::new(ErrorKind::Other, Uuid::new_v4().to_string()),
        );
        download.fail(report.clone());
        let bytes = rmp_serde::to_vec_named(&download).unwrap();
        let legacy: LegacyDownload = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(legacy.error, Some(report.detail()));

        let old = rmp_serde::to_vec_named(&legacy).unwrap();
        let current: Download = rmp_serde::from_slice(&old).unwrap();
        let recovered = current.failure_report().unwrap();
        assert_eq!(recovered.message, report.detail());
        assert_eq!(rmp_serde::from_slice::<Download>(&bytes).unwrap(), download);
        assert_eq!(download.failure_report(), Some(report));
    }
    #[test]
    fn every_mode_reads_the_web_by_default_and_the_network_carries_it() {
        // D-24: Web in every ceiling, and by default wherever a plain
        // conversation starts; only where Network already was does it bring
        // network to commands.
        for mode in [
            Mode::Chat,
            Mode::Plan,
            Mode::Code,
            Mode::Review,
            Mode::Research,
            Mode::Operate,
            Mode::Manage,
        ] {
            assert!(mode.ceiling().contains(&Capability::Web), "{mode:?}");
            assert_eq!(
                mode.default_capabilities().contains(&Capability::Web),
                !mode.agent_only(),
                "{mode:?}"
            );
        }
        assert!(!Mode::Code.ceiling().contains(&Capability::Network));
        assert!(Mode::Code.ceiling().contains(&Capability::Download));
        assert!(Mode::Code.ceiling().contains(&Capability::Browser));
        assert!(
            Mode::Code
                .default_capabilities()
                .contains(&Capability::Download)
        );
        assert!(
            !Mode::Code
                .default_capabilities()
                .contains(&Capability::Browser)
        );
        assert!(!Capability::Web.changes_things());
        assert!(!Capability::Web.toward_project());

        let mut held: BTreeSet<Capability> = [Capability::Network].into();
        Capability::implied(&mut held);
        assert_eq!(held, [Capability::Network, Capability::Web].into());
        let mut held = BTreeSet::new();
        Capability::Network.toggle_in(&mut held, true);
        assert_eq!(held, [Capability::Network, Capability::Web].into());
        // Withdrawing the web withdraws the network that implies it.
        Capability::Web.toggle_in(&mut held, false);
        assert!(held.is_empty());

        // A custom default that grants the network grants the web with it.
        let mut settings = Settings::default();
        if let Some(research) = settings
            .prompts
            .iter_mut()
            .find(|p| p.mode == Mode::Research)
        {
            research.default_capabilities = Some([Capability::Network].into());
        }
        assert_eq!(
            settings.default_capabilities_for(Mode::Research),
            [Capability::Network, Capability::Web].into()
        );
    }
    #[test]
    fn mode_default_capabilities_stay_within_ceiling_and_exclude_secrets() {
        for mode in Mode::ALL {
            let defaults = mode.default_capabilities();
            let ceiling = mode.ceiling();
            assert!(
                defaults.is_subset(&ceiling),
                "{mode:?} defaults must be a subset of its ceiling"
            );
            assert!(!defaults.contains(&Capability::UseSecret));
            assert!(!defaults.contains(&Capability::ManageCredentials));
        }
        let mut settings = Settings::default();
        assert_eq!(
            settings.default_capabilities_for(Mode::Code),
            Mode::Code.default_capabilities()
        );
        // Custom override can narrow to empty and clamps out-of-ceiling entries.
        if let Some(code) = settings.prompts.iter_mut().find(|p| p.mode == Mode::Code) {
            code.default_capabilities = Some(
                [Capability::ReadWorkspace, Capability::UseSecret]
                    .into_iter()
                    .collect(),
            );
        }
        assert_eq!(
            settings.default_capabilities_for(Mode::Code),
            [Capability::ReadWorkspace].into_iter().collect()
        );
    }
    #[test]
    fn startup_has_no_provider_facts_or_implicit_grants() {
        assert!(Settings::default().providers.is_empty());
        assert!(
            Thread::new("New chat".into(), Mode::Code)
                .grant
                .capabilities
                .is_empty()
        );
    }
    #[test]
    fn build_id_and_gateway_outdated_detection_handle_legacy_wire_format() {
        assert!(!BUILD_ID.is_empty());
        assert!(BUILD_ID.starts_with(env!("CARGO_PKG_VERSION")));

        #[derive(Serialize)]
        struct LegacyGatewayInfo {
            pid: u32,
            version: String,
            protocol: u16,
            uptime_seconds: u64,
            data_dir: String,
            active_runs: usize,
            active_downloads: usize,
            accepting_work: Option<bool>,
            vault_paired: Option<bool>,
            tool_defaults: bool,
        }
        let legacy = LegacyGatewayInfo {
            pid: 42,
            version: "0.1.0".into(),
            protocol: 1,
            uptime_seconds: 10,
            data_dir: "/tmp/gw".into(),
            active_runs: 1,
            active_downloads: 2,
            accepting_work: Some(true),
            vault_paired: Some(true),
            tool_defaults: false,
        };
        let bytes = rmp_serde::to_vec_named(&legacy).unwrap();
        let decoded: GatewayInfo = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded.build, None);
        assert!(!decoded.executable_replaced);
        assert!(decoded.is_outdated(BUILD_ID));
        assert!(decoded.needs_restart(BUILD_ID));
        assert_eq!(decoded.active_work(), 3);

        let mut matching = decoded.clone();
        matching.build = Some(BUILD_ID.into());
        assert!(!matching.is_outdated(BUILD_ID));
        assert!(!matching.needs_restart(BUILD_ID));

        let mut replaced = matching.clone();
        replaced.executable_replaced = true;
        assert!(!replaced.is_outdated(BUILD_ID));
        assert!(replaced.needs_restart(BUILD_ID));

        let default_dir = std::path::Path::new("/home/alice/.agent206");
        assert_eq!(
            local_gateway_restart_command(Some("local"), Some(default_dir), Some(default_dir))
                .as_deref(),
            Some("agent206 --gateway=local gateway restart")
        );
        assert_eq!(
            local_gateway_restart_command(
                Some("work local"),
                Some(std::path::Path::new("/tmp/a206 data")),
                Some(default_dir),
            )
            .as_deref(),
            Some("agent206 --data-dir='/tmp/a206 data' --gateway='work local' gateway restart")
        );
        assert_eq!(
            local_gateway_restart_command(None, Some(default_dir), Some(default_dir)),
            None
        );
        assert_eq!(
            local_gateway_restart_command(
                Some("local"),
                Some(std::path::Path::new("relative-profile")),
                Some(default_dir),
            ),
            None
        );

        let mut older = decoded;
        older.build = Some(format!("0.1.0+{}", Uuid::new_v4().simple()));
        assert!(older.is_outdated(BUILD_ID));

        #[derive(Serialize)]
        struct LegacyGatewayReport {
            target: String,
            phase: GatewayPhase,
            info: Option<GatewayInfo>,
            error: Option<String>,
            failure: Option<ErrorReport>,
        }
        let report_bytes = rmp_serde::to_vec_named(&LegacyGatewayReport {
            target: "local".into(),
            phase: GatewayPhase::Running,
            info: Some(matching),
            error: None,
            failure: None,
        })
        .unwrap();
        let report: GatewayReport = rmp_serde::from_slice(&report_bytes).unwrap();
        assert!(!report.pending_restart);
        assert!(report.with_pending_restart(true).pending_restart);
        assert_eq!(
            GatewayAction::RestartWhenIdle.name(),
            "gateway_restart_when_idle"
        );
        assert_eq!(
            GatewayAction::CancelRestart.name(),
            "gateway_cancel_restart"
        );
    }
}
