//! MCP client configuration and status, shared by clients and the gateway.
//!
//! A server entry is user configuration: nothing here enables a server, starts
//! it or grants a thread access to its tools. Imported servers stay disabled.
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

impl McpServerConfig {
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
