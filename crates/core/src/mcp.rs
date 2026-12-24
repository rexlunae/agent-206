//! MCP client configuration and status, shared by clients and the gateway.
//!
//! A server entry is user configuration: nothing here enables a server, starts
//! it or grants a thread access to its tools. Imported servers stay disabled.
use crate::words::Tone;
use crate::{Capability, ErrorReport, Id};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Whether a thread may call one MCP tool, before thread grants are applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPolicy {
    /// Callable without a per-call approval when the thread's grants allow it.
    Allow,
    /// Every call needs the user's approval.
    #[default]
    Ask,
    /// Never offered to a model and never callable.
    Deny,
}
impl ToolPolicy {
    pub const ALL: [Self; 3] = [Self::Allow, Self::Ask, Self::Deny];
    pub fn label(self) -> &'static str {
        match self {
            Self::Allow => "Allow",
            Self::Ask => "Ask",
            Self::Deny => "Deny",
        }
    }
}

/// A user-configured MCP server: an isolated child process over stdio, or,
/// with `http`, a remote server reached over Streamable HTTP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Lowercase ASCII letters, digits and single hyphens; unique per profile.
    pub name: String,
    /// Disabled servers never start. Off unless the user turns it on.
    #[serde(default)]
    pub enabled: bool,
    /// Absolute path of the server program, inside `runtime_root`. Empty
    /// for a remote server.
    #[serde(default)]
    pub executable: String,
    /// Absolute installation directory the sandboxed server may read. Empty
    /// for a remote server.
    #[serde(default)]
    pub runtime_root: String,
    /// Reach the server over Streamable HTTP instead of starting a program.
    /// Its capabilities are then exactly `network`: a thread's data leaves
    /// the machine with every call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<McpHttp>,
    #[serde(default)]
    pub args: Vec<String>,
    /// Non-secret environment for the server. The ambient environment is never
    /// inherited; credentials belong in the vault, not here.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// OS authority given to the server process. A thread may call its tools
    /// only when the thread holds every one of these capabilities.
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
    /// Project whose directory a server with workspace capabilities may use.
    /// Only threads in this project may call such a server.
    #[serde(default)]
    pub project: Option<Id>,
    /// Policy for tools without an entry in `tools`.
    #[serde(default)]
    pub default_policy: ToolPolicy,
    /// Per-tool policy by the server's tool name.
    #[serde(default)]
    pub tools: BTreeMap<String, ToolPolicy>,
    /// Seconds one tool call may run; the gateway default applies when absent.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Mount the user's program directories (`Settings::program_directories`)
    /// read-only and executable, with their programs on `PATH`. Off unless
    /// the user turns it on for this server.
    #[serde(default)]
    pub program_directories: bool,
}
/// Where a remote MCP server is and how it is authenticated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpHttp {
    /// The server's MCP endpoint: HTTPS, or HTTP on a loopback address,
    /// without credentials or a fragment.
    pub url: String,
    /// The vault credential the broker sends as a bearer token. It must be
    /// bound to the URL's origin. `None` for a server that takes none.
    #[serde(default)]
    pub credential: Option<String>,
}

/// The authority a server the gateway runs can be given, with the words the
/// clients say it in.
pub const LOCAL_AUTHORITY: [(Capability, &str); 4] = [
    (Capability::Network, "Network access"),
    (Capability::ReadWorkspace, "Read its project"),
    (Capability::WriteWorkspace, "Change its project"),
    (Capability::Execute, "Run system commands"),
];

impl McpServerConfig {
    /// A new server that is off, asks before every tool call and has no
    /// authority yet.
    fn new(name: &str) -> Self {
        Self {
            name: name.trim().to_owned(),
            enabled: false,
            executable: String::new(),
            runtime_root: String::new(),
            http: None,
            args: vec![],
            env: BTreeMap::new(),
            capabilities: BTreeSet::new(),
            project: None,
            default_policy: ToolPolicy::Ask,
            tools: BTreeMap::new(),
            timeout_seconds: None,
            program_directories: false,
        }
    }

    /// A program on the gateway's computer, as the user describes it:
    /// `args` has one argument a line, and `project` counts only for a
    /// server that may read one.
    pub fn local(
        name: &str,
        executable: &str,
        runtime_root: &str,
        args: &str,
        capabilities: BTreeSet<Capability>,
        project: Option<Id>,
    ) -> Self {
        let lines = args.lines().map(str::trim).filter(|line| !line.is_empty());
        Self {
            executable: executable.trim().to_owned(),
            runtime_root: runtime_root.trim().to_owned(),
            args: lines.map(str::to_owned).collect(),
            project: project.filter(|_| capabilities.contains(&Capability::ReadWorkspace)),
            capabilities,
            ..Self::new(name)
        }
    }

    /// A server reached over HTTP, with network authority only: each call
    /// sends what the tool is given to it.
    pub fn remote(name: &str, url: &str, credential: &str) -> Self {
        let credential = credential.trim();
        Self {
            http: Some(McpHttp {
                url: url.trim().to_owned(),
                credential: (!credential.is_empty()).then(|| credential.to_owned()),
            }),
            capabilities: [Capability::Network].into(),
            ..Self::new(name)
        }
    }

    /// Where it is: the address of a remote server, the program of a local
    /// one.
    pub fn place(&self) -> &str {
        self.http
            .as_ref()
            .map_or(self.executable.as_str(), |http| http.url.as_str())
    }

    /// The authority it has, in words.
    pub fn authority(&self) -> Vec<&'static str> {
        LOCAL_AUTHORITY
            .iter()
            .filter(|(capability, _)| self.capabilities.contains(capability))
            .map(|(_, label)| *label)
            .chain(self.program_directories.then_some("Program directories"))
            .collect()
    }

    pub fn policy(&self, tool: &str) -> ToolPolicy {
        self.tools.get(tool).copied().unwrap_or(self.default_policy)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Failed,
}
impl McpServerState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Failed => "Failed",
        }
    }
    pub fn tone(self) -> Tone {
        match self {
            Self::Disconnected => Tone::Neutral,
            Self::Connecting => Tone::Info,
            Self::Connected => Tone::Success,
            Self::Failed => Tone::Danger,
        }
    }
    /// It runs or is about to, so it can be disconnected.
    pub fn is_up(self) -> bool {
        matches!(self, Self::Connecting | Self::Connected)
    }
}

/// A tool a connected server advertised. Names, descriptions and schemas come
/// from the server and are untrusted display text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// The tool's JSON Schema input document, as the server sent it.
    pub input_schema: String,
}

/// A resource a connected server advertised. URIs, names and descriptions come
/// from the server and are untrusted display text (INT-033).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceInfo {
    pub uri: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}

/// One argument accepted by a server-advertised prompt (INT-033).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPromptArgumentInfo {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
}

/// A prompt a connected server advertised. Names and descriptions come from
/// the server and are untrusted display text (INT-033).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPromptInfo {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub arguments: Vec<McpPromptArgumentInfo>,
}

/// Runtime state of one configured server, reported by the gateway.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub state: McpServerState,
    /// Name and version the server reported during initialization.
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub tools: Vec<McpToolInfo>,
    /// Bounded read-only summary of resources advertised by the server (INT-033).
    #[serde(default)]
    pub resources: Vec<McpResourceInfo>,
    /// Bounded read-only summary of prompts advertised by the server (INT-033).
    #[serde(default)]
    pub prompts: Vec<McpPromptInfo>,
    /// Why the resource summary is empty or stale although the server
    /// advertises resources, for instance a listing over the client's bounds.
    /// The server's tools are unaffected.
    #[serde(default)]
    pub resources_failure: Option<ErrorReport>,
    /// Why the prompt summary is empty or stale; see `resources_failure`.
    #[serde(default)]
    pub prompts_failure: Option<ErrorReport>,
    /// Why the last connection attempt or session failed.
    #[serde(default)]
    pub failure: Option<ErrorReport>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn servers_are_disabled_and_ask_unless_configured_otherwise() {
        let name = uuid::Uuid::new_v4().simple().to_string();
        let tool = uuid::Uuid::new_v4().to_string();
        let config: McpServerConfig = toml::from_str(&format!(
            "name = \"{name}\"\nexecutable = \"/opt/a/server\"\nruntime_root = \"/opt/a\"\n[tools]\n\"{tool}\" = \"allow\"\n"
        ))
        .unwrap();
        assert!(!config.enabled);
        assert!(config.capabilities.is_empty());
        assert!(!config.program_directories);
        assert_eq!(config.policy(&tool), ToolPolicy::Allow);
        assert_eq!(config.policy("other"), ToolPolicy::Ask);
    }

    #[test]
    fn a_new_server_is_off_asks_first_and_has_only_what_it_was_given() {
        let name = uuid::Uuid::new_v4().simple().to_string();
        let project = uuid::Uuid::new_v4();
        let reads: BTreeSet<_> = [Capability::ReadWorkspace, Capability::Network].into();
        let local = |capabilities, project| {
            McpServerConfig::local(
                &format!(" {name} "),
                " /opt/a/server ",
                "/opt/a",
                "--stdio\n\n  --quiet \n",
                capabilities,
                project,
            )
        };
        let server = local(reads.clone(), Some(project));
        assert_eq!(server.name, name);
        assert!(!server.enabled);
        assert_eq!(server.policy(&name), ToolPolicy::Ask);
        assert_eq!(server.args, ["--stdio", "--quiet"]);
        assert_eq!(server.place(), "/opt/a/server");
        assert_eq!(server.project, Some(project));
        assert_eq!(server.authority(), ["Network access", "Read its project"]);
        let blind = local([Capability::Network].into(), Some(project));
        assert_eq!(blind.project, None, "it may not read the project");

        let url = format!("https://{name}.example/mcp");
        let remote = McpServerConfig::remote(&name, &format!(" {url} "), "  ");
        assert_eq!(remote.place(), url);
        assert_eq!(remote.capabilities, [Capability::Network].into());
        assert_eq!(remote.http.unwrap().credential, None);
        let signed = McpServerConfig::remote(&name, &url, &format!(" {name} "));
        assert_eq!(signed.http.unwrap().credential, Some(name));
    }

    #[test]
    fn server_status_deserializes_without_resources_or_prompts_for_compat() {
        let legacy = serde_json::json!({
            "name": "legacy",
            "state": "connected",
            "server": "srv 1",
            "tools": [],
            "failure": null
        });
        let status: McpServerStatus = serde_json::from_value(legacy).unwrap();
        assert_eq!(status.name, "legacy");
        assert_eq!(status.state, McpServerState::Connected);
        assert!(status.resources.is_empty());
        assert!(status.prompts.is_empty());
    }
}
