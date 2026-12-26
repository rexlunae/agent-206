//! The application as agents see it (docs/spec/app.md, APP-001 – APP-041,
//! decision D-17).
//!
//! Every page and Settings section a user can open is a [`Place`]. Clients
//! map each place to their own route, so an agent that names a place can
//! have it opened in the user's app. Every setting an agent may read is a
//! [`Setting`], shown at one place:
//!
//! - settings that shape only the user's own view of the app are
//!   [`Guard::Agent`]: an agent holding [`Capability::ChangeSettings`] may
//!   change them, and its call asks the user until the user allows it;
//! - settings that govern the vault, credentials, outside services or what
//!   agents themselves may do are [`Guard::User`]: an agent may read them,
//!   open them and ask the user for a change, which only the user makes
//!   (AUTH-004).
//!
//! The values an agent reads hold credential *names*, never values
//! (AUTH-060), and leave out what a setting keeps only for the program it
//! starts, such as an MCP server's environment values.
use crate::{Capability, ModelKey, Settings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Reads what a place holds, or lists every place.
pub const READ: &str = "app_read";
/// Shows the user a button that opens a place in their app.
pub const OPEN: &str = "app_open";
/// Changes a setting agents may change.
pub const CHANGE: &str = "app_change";
/// Asks the user for a change at a place, which only the user makes.
pub const REQUEST: &str = "app_request";
/// Longest `why` an agent gives, in bytes.
pub const MAX_WHY: usize = 1024;
/// Longest `details` of a request, in bytes.
pub const MAX_DETAILS: usize = 4096;
/// Most settings one request proposes.
pub const MAX_CHANGES: usize = 16;
/// Longest serialized proposed value, in bytes.
pub const MAX_VALUE: usize = 4096;

/// The arguments of [`OPEN`], as the gateway accepted them and a client
/// renders them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opening {
    pub place: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub why: String,
}

/// The arguments of [`REQUEST`]: what the agent asks the user to change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeRequest {
    pub place: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub why: String,
    /// Settings shown at `place`, each with the value proposed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ProposedValue>,
    /// What to change that no [`Setting`] names, such as a credential's
    /// agent access list, in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

/// Most requests a conversation keeps open at once; an agent must wait for
/// the user to settle one before asking again.
pub const MAX_OPEN_REQUESTS: usize = 8;
/// Most settled requests a conversation keeps, newest first, so its agent
/// can see what the user did.
pub const MAX_SETTLED_REQUESTS: usize = 16;

/// A request an agent made with [`REQUEST`], kept on its conversation until
/// the user settles it (APP-022).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppRequest {
    /// The gateway's ID for it.
    pub id: crate::Id,
    /// The tool call that made it.
    pub call: String,
    /// When it was made, in Unix seconds.
    pub at: u64,
    pub request: ChangeRequest,
    pub state: AppRequestState,
}

/// Where a request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppRequestState {
    /// Waiting for the user.
    Open,
    /// The user applied the proposed values through the gateway.
    Applied,
    /// The user marked it done after making the change on the page.
    Done,
    /// The user turned it down.
    Dismissed,
}
impl AppRequestState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Applied => "applied",
            Self::Done => "done",
            Self::Dismissed => "dismissed",
        }
    }
}

/// How the user settles a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settle {
    /// Apply its proposed values: refused unless every one is
    /// [`Setting::user_applies`].
    Apply,
    /// The user made the change themselves.
    Done,
    Dismiss,
}

impl ChangeRequest {
    /// Its proposed values as known settings, leaving out names no setting
    /// has (the gateway refuses those when the request is made).
    pub fn proposed(&self) -> Vec<(Setting, Value)> {
        self.changes
            .iter()
            .filter_map(|change| {
                Some((Setting::parse(&change.setting).ok()?, change.value.clone()))
            })
            .collect()
    }
    /// The gateway can apply it for the user: it proposes values, the
    /// gateway can apply each from a value, and it asks for nothing else in
    /// words, which applying would leave undone.
    pub fn applies(&self) -> bool {
        !self.changes.is_empty()
            && self.details.as_deref().is_none_or(|d| d.trim().is_empty())
            && self.changes.len() == self.proposed().len()
            && self
                .proposed()
                .iter()
                .all(|(setting, _)| setting.user_applies())
    }
}

/// One setting and the value an agent proposes for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedValue {
    pub setting: String,
    pub value: Value,
}

/// A page or Settings section of the app that a user can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Place {
    Home,
    Conversations,
    /// One conversation; needs its ID.
    Conversation,
    Waiting,
    Projects,
    /// The work board, of one project when an ID is given.
    Work,
    Running,
    Activity,
    Agents,
    /// One agent: what it is, where it works and its queue; needs its ID.
    Agent,
    Schedules,
    /// Decision graphs agents saved, with their runs.
    Graphs,
    Extensions,
    /// Project memory, of one project when an ID is given.
    Memory,
    Documents,
    /// Model browser organized by source (Hugging Face, OpenFace).
    Models,
    Downloads,
    General,
    Appearance,
    Connections,
    Messengers,
    Joshua,
    Tools,
    Security,
    Gateway,
    Import,
}

/// What a place needs to be opened besides its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takes {
    Nothing,
    /// A conversation ID.
    Conversation,
    /// An agent ID.
    Agent,
    /// A project ID, or none for every project.
    Project,
}

impl Place {
    pub const ALL: [Self; 26] = [
        Self::Home,
        Self::Conversations,
        Self::Conversation,
        Self::Waiting,
        Self::Projects,
        Self::Work,
        Self::Running,
        Self::Activity,
        Self::Agents,
        Self::Agent,
        Self::Schedules,
        Self::Graphs,
        Self::Extensions,
        Self::Memory,
        Self::Documents,
        Self::Models,
        Self::Downloads,
        Self::General,
        Self::Appearance,
        Self::Connections,
        Self::Messengers,
        Self::Joshua,
        Self::Tools,
        Self::Security,
        Self::Gateway,
        Self::Import,
    ];

    /// The name agents and links use; stable once published.
    pub fn name(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Conversations => "conversations",
            Self::Conversation => "conversation",
            Self::Waiting => "inbox",
            Self::Projects => "projects",
            Self::Work => "work",
            Self::Running => "running",
            Self::Activity => "activity",
            Self::Agents => "agents",
            Self::Agent => "agent",
            Self::Schedules => "schedules",
            Self::Graphs => "graphs",
            Self::Extensions => "extensions",
            Self::Memory => "memory",
            Self::Documents => "documents",
            Self::Models => "models",
            Self::Downloads => "downloads",
            Self::General => "settings.general",
            Self::Appearance => "settings.appearance",
            Self::Connections => "settings.connections",
            Self::Messengers => "settings.messengers",
            Self::Joshua => "settings.joshua",
            Self::Tools => "settings.tools",
            Self::Security => "settings.security",
            Self::Gateway => "settings.gateway",
            Self::Import => "settings.import",
        }
    }

    /// The place named `name`.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|place| place.name() == name)
    }

    /// The heading the user sees.
    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Conversations => "Chat",
            Self::Conversation => "Conversation",
            Self::Waiting => "Inbox",
            Self::Projects => "Projects",
            Self::Work => "Work board",
            Self::Running => "Running",
            Self::Activity => "Activity",
            Self::Agents => "Agents",
            Self::Agent => "Agent",
            Self::Schedules => "Schedules",
            Self::Graphs => "Graphs",
            Self::Extensions => "Extensions",
            Self::Memory => "Memory",
            Self::Documents => "Files & git",
            Self::Models => "Models",
            Self::Downloads => "Downloads",
            Self::General => "Settings",
            Self::Appearance => "Appearance",
            Self::Connections => "Connections",
            Self::Messengers => "Messengers",
            Self::Joshua => "Joshua",
            Self::Tools => "Commands & git",
            Self::Security => "Security",
            Self::Gateway => "Gateway",
            Self::Import => "Import",
        }
    }

    /// What the user finds and does there, for agents choosing a place.
    pub fn about(self) -> &'static str {
        match self {
            Self::Home => "What needs the user, recent conversations and work.",
            Self::Conversations => "Every conversation, with pinned ones first.",
            Self::Conversation => "One conversation: its messages, tools, helpers and plan.",
            Self::Waiting => "Approvals and questions waiting for the user.",
            Self::Projects => "Projects and their folders.",
            Self::Work => {
                "The ticket board: tickets, their trail between agents and each agent's queue."
            }
            Self::Running => "Conversations and helpers running now, with pause and stop.",
            Self::Activity => "The gateway's journal of what happened.",
            Self::Agents => "Agent definitions: role, function, models, grants and staffing.",
            Self::Agent => {
                "One agent: its definition, where it is staffed, its grants and its queue."
            }
            Self::Schedules => "Scheduled messages and triggers, with their run history.",
            Self::Graphs => {
                "Decision graphs agents saved, by owner, with their steps and recent runs; disable or delete them."
            }
            Self::Extensions => {
                "Installed extensions and their permissions, proposals, MCP servers and skills."
            }
            Self::Memory => "Project memory files.",
            Self::Documents => "Project files, documents and git status.",
            Self::Models => {
                "Model browser organized by source (Hugging Face, OpenFace) for downloading local models."
            }
            Self::Downloads => "Files downloaded for conversations.",
            Self::General => {
                "Defaults for new conversations (model, tool budget) and each mode's prompt and default permissions."
            }
            Self::Appearance => "Design, palette, color scheme and contrast.",
            Self::Connections => {
                "Model provider connections, coding backends and web search services."
            }
            Self::Messengers => {
                "Chat services agents answer on, which chats and senders they accept."
            }
            Self::Joshua => "The local model engine: instances and their models.",
            Self::Tools => {
                "Program directories sandboxed commands may run, and the credentials git uses per forge."
            }
            Self::Security => {
                "The vault: credentials, their policies and agent access lists, leases, authentication."
            }
            Self::Gateway => {
                "The gateway's status, pairing with the vault and other gateways, start and stop."
            }
            Self::Import => "Importing connections and messengers from other tools.",
        }
    }

    /// What naming this place needs besides its name.
    pub fn takes(self) -> Takes {
        match self {
            Self::Conversation => Takes::Conversation,
            Self::Agent => Takes::Agent,
            Self::Work | Self::Memory => Takes::Project,
            _ => Takes::Nothing,
        }
    }

    /// Changes there govern the vault, credentials, outside services or what
    /// agents may do, so agents only open it and ask (APP-020).
    pub fn user_only(self) -> bool {
        match self {
            Self::Agents
            | Self::Agent
            | Self::Extensions
            | Self::Connections
            | Self::Messengers
            | Self::Tools
            | Self::Security
            | Self::Gateway
            | Self::Graphs
            | Self::Import => true,
            Self::Home
            | Self::Conversations
            | Self::Conversation
            | Self::Waiting
            | Self::Projects
            | Self::Work
            | Self::Running
            | Self::Activity
            | Self::Schedules
            | Self::Memory
            | Self::Documents
            | Self::Models
            | Self::Downloads
            | Self::General
            | Self::Appearance
            | Self::Joshua => false,
        }
    }
}

/// Who may change a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Guard {
    /// It shapes only the user's own view of the app: an agent with
    /// [`Capability::ChangeSettings`] may change it, asking the user until
    /// the user allows the tool.
    Agent,
    /// It governs the vault, credentials, outside services or what agents
    /// may do: only the user changes it; an agent asks.
    User,
}

/// A setting agents can read, by the name they use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Setting {
    ThemeDesign,
    ThemePalette,
    ThemeScheme,
    ThemeContrast,
    DefaultModel,
    PinnedConversations,
    DefaultToolBudget,
    ModePrompts,
    Providers,
    CodingBackends,
    SearchServices,
    Messengers,
    McpServers,
    Skills,
    ProgramDirectories,
    GitCredentials,
    FolderGrants,
    WorkspaceTrust,
}

/// The theme designs clients offer, by name. The UI checks this against its
/// toolkit's own list, so a new design must be added here to be chosen.
pub const THEME_DESIGNS: &[&str] = &[
    "future",
    "clarity",
    "helix",
    "forest",
    "editorial",
    "graphite",
    "ocean",
    "ember",
    "blueprint",
    "bloom",
    "aurora",
    "candy",
    "solar",
    "nocturne",
    "arcade",
    "parchment",
    "bubble",
    "garnet",
    "origami",
    "sundown",
    "pride",
];
/// The theme palettes clients offer, by name, checked like [`THEME_DESIGNS`].
pub const THEME_PALETTES: &[&str] = &[
    "default", "blue", "violet", "forest", "ink", "teal", "ember", "rose", "amber", "helix",
];
/// Most conversations that may be pinned.
pub const MAX_PINS: usize = 64;

/// Why an agent's change to a setting was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingError {
    #[error("unknown setting `{0}`")]
    Unknown(String),
    #[error(
        "only the user changes `{}`: open {} for them and ask, with app_request",
        .0.name(),
        .0.place().name()
    )]
    UserOnly(Setting),
    #[error(
        "the app does not apply `{}` from a value: change it on {}",
        .0.name(),
        .0.place().label()
    )]
    NotApplied(Setting),
    #[error("`{}` must be {expected}", setting.name())]
    Value {
        setting: Setting,
        expected: &'static str,
    },
}

impl Setting {
    pub const ALL: [Self; 18] = [
        Self::ThemeDesign,
        Self::ThemePalette,
        Self::ThemeScheme,
        Self::ThemeContrast,
        Self::DefaultModel,
        Self::PinnedConversations,
        Self::DefaultToolBudget,
        Self::ModePrompts,
        Self::Providers,
        Self::CodingBackends,
        Self::SearchServices,
        Self::Messengers,
        Self::McpServers,
        Self::Skills,
        Self::ProgramDirectories,
        Self::GitCredentials,
        Self::FolderGrants,
        Self::WorkspaceTrust,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::ThemeDesign => "theme_design",
            Self::ThemePalette => "theme_palette",
            Self::ThemeScheme => "theme_scheme",
            Self::ThemeContrast => "theme_contrast",
            Self::DefaultModel => "default_model",
            Self::PinnedConversations => "pinned_conversations",
            Self::DefaultToolBudget => "default_tool_budget",
            Self::ModePrompts => "mode_prompts",
            Self::Providers => "providers",
            Self::CodingBackends => "coding_backends",
            Self::SearchServices => "search_services",
            Self::Messengers => "messengers",
            Self::McpServers => "mcp_servers",
            Self::Skills => "skills",
            Self::ProgramDirectories => "program_directories",
            Self::GitCredentials => "git_credentials",
            Self::FolderGrants => "folder_grants",
            Self::WorkspaceTrust => "workspace_trust",
        }
    }

    pub fn parse(name: &str) -> Result<Self, SettingError> {
        Self::ALL
            .into_iter()
            .find(|setting| setting.name() == name)
            .ok_or_else(|| SettingError::Unknown(name.to_owned()))
    }

    /// What the user sees it as.
    pub fn label(self) -> &'static str {
        match self {
            Self::ThemeDesign => "Design",
            Self::ThemePalette => "Palette",
            Self::ThemeScheme => "Color scheme",
            Self::ThemeContrast => "Contrast",
            Self::DefaultModel => "Default model for new conversations",
            Self::PinnedConversations => "Pinned conversations",
            Self::DefaultToolBudget => "Default tool budget for new conversations",
            Self::ModePrompts => "Mode prompts and default permissions",
            Self::Providers => "Model provider connections",
            Self::CodingBackends => "Coding backends",
            Self::SearchServices => "Web search services",
            Self::Messengers => "Messengers",
            Self::McpServers => "MCP servers",
            Self::Skills => "Approved skills",
            Self::ProgramDirectories => "Program directories",
            Self::GitCredentials => "Git credentials per forge",
            Self::FolderGrants => "Folders agents may use outside projects",
            Self::WorkspaceTrust => "Trusted workspaces (Workspace Trust / Restricted Mode)",
        }
    }

    /// Where the user finds it.
    pub fn place(self) -> Place {
        match self {
            Self::ThemeDesign | Self::ThemePalette | Self::ThemeScheme | Self::ThemeContrast => {
                Place::Appearance
            }
            Self::DefaultModel | Self::DefaultToolBudget | Self::ModePrompts => Place::General,
            Self::PinnedConversations => Place::Conversations,
            Self::Providers | Self::CodingBackends | Self::SearchServices => Place::Connections,
            Self::Messengers => Place::Messengers,
            Self::McpServers | Self::Skills => Place::Extensions,
            Self::ProgramDirectories
            | Self::GitCredentials
            | Self::FolderGrants
            | Self::WorkspaceTrust => Place::Tools,
        }
    }

    /// Who may change it (APP-010, APP-020).
    pub fn guard(self) -> Guard {
        match self {
            Self::ThemeDesign
            | Self::ThemePalette
            | Self::ThemeScheme
            | Self::ThemeContrast
            | Self::DefaultModel
            | Self::PinnedConversations => Guard::Agent,
            // Budgets and prompts bound what agents do; the rest spend
            // credentials, reach outside services, add tools or loosen the
            // sandbox.
            Self::DefaultToolBudget
            | Self::ModePrompts
            | Self::Providers
            | Self::CodingBackends
            | Self::SearchServices
            | Self::Messengers
            | Self::McpServers
            | Self::Skills
            | Self::ProgramDirectories
            | Self::GitCredentials
            | Self::FolderGrants
            | Self::WorkspaceTrust => Guard::User,
        }
    }

    /// What a value of it looks like, for agents writing one.
    pub fn expects(self) -> &'static str {
        match self {
            Self::ThemeDesign => "one of the designs app_read gives for settings.appearance",
            Self::ThemePalette => {
                "one of the palettes app_read gives for settings.appearance, or null for the design's own"
            }
            Self::ThemeScheme => "\"system\", \"light\" or \"dark\"",
            Self::ThemeContrast => "\"system\" or \"high\"",
            Self::DefaultModel => {
                "{\"connection\": ID, \"model\": NAME} from a connected catalog, or null"
            }
            Self::PinnedConversations => "a list of conversation IDs, most recently pinned first",
            _ => "changed only by the user",
        }
    }

    /// Its value in `settings`, as agents read it: credential names only,
    /// and nothing a setting keeps only for a program it starts.
    pub fn read(self, settings: &Settings) -> Value {
        match self {
            Self::ThemeDesign => json!(settings.theme_design),
            Self::ThemePalette => json!(settings.theme_palette),
            Self::ThemeScheme => json!(settings.theme_scheme),
            Self::ThemeContrast => json!(settings.theme_contrast),
            Self::DefaultModel => json!(settings.default_model.as_ref().map(model)),
            Self::PinnedConversations => json!(settings.pinned_threads),
            Self::DefaultToolBudget => json!({
                "rounds": settings.default_tool_budget.rounds,
                "tool_calls": settings.default_tool_budget.tool_calls,
                "tokens": settings.default_tool_budget.tokens,
            }),
            Self::ModePrompts => Value::Array(
                settings
                    .prompts
                    .iter()
                    .map(|prompt| {
                        json!({
                            "mode": prompt.mode.label(),
                            "prompt": prompt.prompt,
                            "default_permissions": prompt.default_capabilities.as_ref().map(capabilities),
                        })
                    })
                    .collect(),
            ),
            Self::Providers => Value::Array(
                settings
                    .providers
                    .iter()
                    .map(|provider| {
                        json!({
                            "id": provider.id,
                            "label": provider.label,
                            "base_url": provider.base_url,
                            "api": format!("{:?}", provider.api),
                            "credential": provider.credential,
                        })
                    })
                    .collect(),
            ),
            Self::CodingBackends => Value::Array(
                settings
                    .backends
                    .iter()
                    .map(|backend| {
                        json!({
                            "kind": backend.kind.label(),
                            "agent": backend.agent.as_ref().map(|agent| agent.id.as_str()),
                            "executable": backend.executable,
                            "program_directories": backend.program_directories,
                        })
                    })
                    .collect(),
            ),
            Self::SearchServices => Value::Array(
                settings
                    .search_services
                    .iter()
                    .map(|service| {
                        json!({
                            "id": service.id,
                            "label": service.label,
                            "api": format!("{:?}", service.api),
                            "base_url": service.base_url,
                            "credential": service.credential,
                        })
                    })
                    .collect(),
            ),
            Self::Messengers => Value::Array(
                settings
                    .messengers
                    .iter()
                    .map(|messenger| {
                        json!({
                            "name": messenger.name,
                            "kind": format!("{:?}", messenger.kind),
                            "enabled": messenger.enabled,
                            "credential": messenger.credential,
                            "endpoint": messenger.endpoint,
                            "allowed_chats": messenger.allowed_chats.len(),
                            "allowed_senders": messenger.allowed_users.len(),
                            "mode": messenger.mode.label(),
                        })
                    })
                    .collect(),
            ),
            Self::McpServers => Value::Array(
                settings
                    .mcp_servers
                    .iter()
                    .map(|server| {
                        json!({
                            "name": server.name,
                            "enabled": server.enabled,
                            "remote": server.http.is_some(),
                            "executable": server.executable,
                            // Names only: values are for the server program.
                            "environment": server.env.keys().collect::<Vec<_>>(),
                            "permissions": capabilities(&server.capabilities),
                            "project": server.project,
                        })
                    })
                    .collect(),
            ),
            Self::Skills => json!({
                "everywhere": settings.enabled_skills.keys().collect::<Vec<_>>(),
                "per_project": settings
                    .enabled_project_skills
                    .iter()
                    .map(|(project, skills)| (project.to_string(), skills.keys().collect::<Vec<_>>()))
                    .collect::<std::collections::BTreeMap<_, _>>(),
            }),
            Self::ProgramDirectories => json!(settings.program_directories),
            Self::GitCredentials => Value::Array(
                settings
                    .git_credentials
                    .iter()
                    .map(|git| {
                        json!({
                            "origin": git.origin,
                            "username": git.username,
                            "credential": git.credential,
                        })
                    })
                    .collect(),
            ),
            Self::FolderGrants => Value::Array(
                settings
                    .folder_grants
                    .iter()
                    .map(|grant| {
                        json!({
                            "path": grant.path,
                            "write": grant.write,
                            "holder": grant.holder,
                            "expires_at": grant.expires_at,
                        })
                    })
                    .collect(),
            ),
            Self::WorkspaceTrust => Value::Array(
                settings
                    .trusted_workspaces
                    .iter()
                    .map(|(path, record)| {
                        json!({
                            "path": path,
                            "trusted": record.trusted,
                            "updated_at_ms": record.updated_at_ms,
                            "note": record.note,
                        })
                    })
                    .collect(),
            ),
        }
    }

    /// The gateway can apply a proposed value of it when the user asks
    /// (APP-023): the settings agents may change, the default tool budget
    /// and program directories. Lists of connections, messengers, servers,
    /// credentials, prompts and skills are changed by the user on the page.
    pub fn user_applies(self) -> bool {
        self.guard() == Guard::Agent
            || matches!(self, Self::DefaultToolBudget | Self::ProgramDirectories)
    }

    /// Change it in `settings` to a value an agent proposed, because the
    /// user asked to apply it. The gateway still validates the whole result
    /// as it does any edit of the user's.
    pub fn apply_for_user(
        self,
        settings: &mut Settings,
        value: &Value,
        models: impl Fn(&ModelKey) -> bool,
    ) -> Result<(), SettingError> {
        let bad = |expected| SettingError::Value {
            setting: self,
            expected,
        };
        match self {
            Self::DefaultToolBudget => {
                let object = value
                    .as_object()
                    .filter(|o| {
                        o.keys()
                            .all(|k| matches!(k.as_str(), "rounds" | "tool_calls" | "tokens"))
                    })
                    .ok_or(bad(BUDGET))?;
                let count = |name: &str| -> Result<Option<u64>, SettingError> {
                    match object.get(name) {
                        None => Ok(None),
                        Some(Value::Null) if name == "tokens" => Ok(None),
                        Some(v) => v.as_u64().map(Some).ok_or(bad(BUDGET)),
                    }
                };
                let small = |n: u64| u32::try_from(n).map_err(|_| bad(BUDGET));
                let budget = &mut settings.default_tool_budget;
                if let Some(rounds) = count("rounds")? {
                    budget.rounds = small(rounds)?;
                }
                if let Some(calls) = count("tool_calls")? {
                    budget.tool_calls = small(calls)?;
                }
                if object.contains_key("tokens") {
                    budget.tokens = count("tokens")?;
                }
                Ok(())
            }
            Self::ProgramDirectories => {
                let directories: Vec<std::path::PathBuf> = serde_json::from_value(value.clone())
                    .map_err(|_| bad("a list of absolute directories"))?;
                if directories.iter().any(|d| !d.is_absolute()) {
                    return Err(bad("a list of absolute directories"));
                }
                settings.program_directories = directories;
                Ok(())
            }
            _ if self.guard() == Guard::Agent => self.apply(settings, value, models),
            _ => Err(SettingError::NotApplied(self)),
        }
    }

    /// Change it in `settings` to `value`, which an agent wrote. Refuses
    /// every [`Guard::User`] setting. The gateway still validates the
    /// whole result as it does a user's edit; `models` says whether a
    /// connected catalog lists a model.
    pub fn apply(
        self,
        settings: &mut Settings,
        value: &Value,
        models: impl Fn(&ModelKey) -> bool,
    ) -> Result<(), SettingError> {
        let bad = |expected| SettingError::Value {
            setting: self,
            expected,
        };
        match self {
            Self::ThemeDesign => {
                settings.theme_design =
                    one_of(value, THEME_DESIGNS).ok_or(bad("a design app_read lists"))?
            }
            Self::ThemePalette => {
                settings.theme_palette = match value {
                    Value::Null => None,
                    value => Some(
                        one_of(value, THEME_PALETTES)
                            .ok_or(bad("a palette app_read lists, or null"))?,
                    ),
                }
            }
            Self::ThemeScheme => {
                settings.theme_scheme =
                    one_of(value, &["system", "light", "dark"]).ok_or(bad(self.expects()))?
            }
            Self::ThemeContrast => {
                settings.theme_contrast =
                    one_of(value, &["system", "high"]).ok_or(bad(self.expects()))?
            }
            Self::DefaultModel => {
                settings.default_model = match value {
                    Value::Null => None,
                    value => {
                        let key = model_key(value).ok_or(bad(self.expects()))?;
                        if !models(&key) {
                            return Err(bad("a model a connected catalog lists"));
                        }
                        Some(key)
                    }
                }
            }
            Self::PinnedConversations => {
                let pins: Vec<crate::Id> =
                    serde_json::from_value(value.clone()).map_err(|_| bad(self.expects()))?;
                let unique: std::collections::BTreeSet<_> = pins.iter().collect();
                if unique.len() != pins.len() || pins.len() > MAX_PINS {
                    return Err(bad("at most 64 distinct conversation IDs"));
                }
                settings.pinned_threads = pins;
            }
            _ => return Err(SettingError::UserOnly(self)),
        }
        Ok(())
    }
}

const BUDGET: &str = "{\"rounds\": N, \"tool_calls\": N, \"tokens\": N or null}";

fn one_of(value: &Value, choices: &[&str]) -> Option<String> {
    let text = value.as_str()?;
    choices.contains(&text).then(|| text.to_owned())
}

fn model(key: &ModelKey) -> Value {
    json!({"connection": key.provider, "model": key.model})
}

fn model_key(value: &Value) -> Option<ModelKey> {
    let object = value.as_object()?;
    if object.len() != 2 {
        return None;
    }
    Some(ModelKey {
        provider: object.get("connection")?.as_str()?.parse().ok()?,
        model: object.get("model")?.as_str()?.to_owned(),
    })
}

fn capabilities(set: &std::collections::BTreeSet<Capability>) -> Vec<&'static str> {
    set.iter().map(|capability| capability.label()).collect()
}

/// The settings shown at `place`.
pub fn settings_at(place: Place) -> impl Iterator<Item = Setting> {
    Setting::ALL
        .into_iter()
        .filter(move |setting| setting.place() == place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_are_unique() {
        for place in Place::ALL {
            assert_eq!(Place::parse(place.name()), Some(place));
        }
        assert_eq!(Place::parse("models"), Some(Place::Models));
        assert_eq!(Place::Models.label(), "Models");
        for setting in Setting::ALL {
            assert_eq!(Setting::parse(setting.name()), Ok(setting));
        }
        let names: std::collections::BTreeSet<_> = Place::ALL.iter().map(|p| p.name()).collect();
        assert_eq!(names.len(), Place::ALL.len());
    }

    /// APP-020: everything that governs credentials, outside services or
    /// agents' authority is the user's, and is shown at a user-only place.
    #[test]
    fn agents_change_only_their_users_view() {
        let agent: Vec<_> = Setting::ALL
            .into_iter()
            .filter(|s| s.guard() == Guard::Agent)
            .collect();
        assert_eq!(
            agent,
            [
                Setting::ThemeDesign,
                Setting::ThemePalette,
                Setting::ThemeScheme,
                Setting::ThemeContrast,
                Setting::DefaultModel,
                Setting::PinnedConversations,
            ]
        );
        for setting in agent {
            assert!(!setting.place().user_only(), "{setting:?}");
        }
        for place in [Place::Security, Place::Agent, Place::Agents, Place::Gateway] {
            assert!(place.user_only());
        }
        let mut settings = Settings::default();
        for setting in Setting::ALL
            .into_iter()
            .filter(|s| s.guard() == Guard::User)
        {
            assert_eq!(
                setting.apply(&mut settings, &json!(null), |_| true),
                Err(SettingError::UserOnly(setting))
            );
        }
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn values_are_checked() {
        let mut settings = Settings::default();
        Setting::ThemeScheme
            .apply(&mut settings, &json!("dark"), |_| true)
            .unwrap();
        assert_eq!(settings.theme_scheme, "dark");
        assert!(
            Setting::ThemeScheme
                .apply(&mut settings, &json!("purple"), |_| true)
                .is_err()
        );
        for unknown in ["<script>", "not-a-design"] {
            assert!(
                Setting::ThemeDesign
                    .apply(&mut settings, &json!(unknown), |_| true)
                    .is_err()
            );
        }
        Setting::ThemePalette
            .apply(&mut settings, &json!(THEME_PALETTES[1]), |_| true)
            .unwrap();
        Setting::ThemePalette
            .apply(&mut settings, &json!(null), |_| true)
            .unwrap();
        assert_eq!(settings.theme_palette, None);
        let provider = crate::Id::new_v4();
        let wanted = json!({"connection": provider, "model": "m"});
        assert!(
            Setting::DefaultModel
                .apply(&mut settings, &wanted, |_| false)
                .is_err()
        );
        Setting::DefaultModel
            .apply(&mut settings, &wanted, |_| true)
            .unwrap();
        assert_eq!(Setting::DefaultModel.read(&settings), wanted);
        let id = crate::Id::new_v4();
        assert!(
            Setting::PinnedConversations
                .apply(&mut settings, &json!([id, id]), |_| true)
                .is_err()
        );
        Setting::PinnedConversations
            .apply(&mut settings, &json!([id]), |_| true)
            .unwrap();
        assert_eq!(settings.pinned_threads, [id]);
    }

    /// AUTH-060: reading shows credential names and leaves out an MCP
    /// server's environment values.
    #[test]
    fn reading_leaves_out_program_environment_values() {
        let mut settings = Settings::default();
        let server: crate::mcp::McpServerConfig = serde_json::from_value(json!({
            "name": "files",
            "env": {"TOKEN": "s3cret"},
        }))
        .unwrap();
        settings.mcp_servers.push(server);
        let read = Setting::McpServers.read(&settings).to_string();
        assert!(read.contains("TOKEN"));
        assert!(!read.contains("s3cret"));
    }
}
