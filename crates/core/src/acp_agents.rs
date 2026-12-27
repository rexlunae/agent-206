//! ACP agents the user installed and signed in to themselves.
//!
//! An ACP agent is a coding agent such as Gemini CLI, Antigravity, Copilot
//! CLI or Cline that speaks the Agent Client Protocol on stdio. Agent 206
//! launches the user's own unmodified installation in its OS sandbox and
//! drives it as an ACP client. The agent uses its vendor's own sign-in,
//! completed in the vendor's own flow and kept in a private profile that only
//! that agent's sandbox mounts: Agent 206 never reads, stores, copies or
//! forwards the vendor's tokens. See `docs/acp-agents.md` for each vendor's
//! terms.
//!
//! Presets name each agent and how it is launched and signed in to. They hold
//! no models, limits or prices: an agent reports its own.
use crate::{ErrorReport, Id};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

/// How a configured ACP agent is launched. Part of a
/// [`crate::BackendConfig`] whose kind is [`crate::CodingBackend::Acp`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgent {
    /// Stable identifier, unique among configured agents: a preset's ID or
    /// one the user chose. Lowercase ASCII letters, digits and `-`.
    pub id: String,
    /// The name shown in conversations.
    pub label: String,
    /// Arguments that start the agent's ACP mode on stdio, such as `--acp`.
    #[serde(default)]
    pub args: Vec<String>,
    /// The program, beside the executable in its installation, that signs
    /// in when run in a terminal; `None` for the executable itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_program: Option<String>,
    /// Arguments that start the vendor's own sign-in when that program is
    /// run in a terminal; empty when it signs in on its first interactive
    /// start.
    #[serde(default)]
    pub login_args: Vec<String>,
    /// The only hosts the agent may reach, on port 443 through Agent 206's
    /// tunnel proxy: its vendor's sign-in and model endpoints. An entry
    /// with a leading dot also allows names under it.
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// Why an ACP agent configuration was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AcpAgentError {
    #[error("an ACP agent ID is 1 to 32 lowercase letters, digits or dashes")]
    Id,
    #[error("an ACP agent needs a name")]
    Label,
    #[error(
        "ACP agent arguments are at most 16, each under 256 characters with no control characters"
    )]
    Arguments,
    #[error("an ACP agent's hosts are at most 64 DNS names")]
    Hosts,
    #[error("an ACP agent's sign-in program is a file name in its installation")]
    LoginProgram,
}

impl AcpAgent {
    pub fn validate(&self) -> Result<(), AcpAgentError> {
        let id_ok = (1..=32).contains(&self.id.len())
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !id_ok {
            return Err(AcpAgentError::Id);
        }
        if self.label.trim().is_empty() || self.label.chars().any(char::is_control) {
            return Err(AcpAgentError::Label);
        }
        for args in [&self.args, &self.login_args] {
            if args.len() > 16
                || args
                    .iter()
                    .any(|arg| arg.len() >= 256 || arg.chars().any(char::is_control))
            {
                return Err(AcpAgentError::Arguments);
            }
        }
        let host_ok = |host: &String| {
            let name = host.strip_prefix('.').unwrap_or(host);
            (1..=253).contains(&name.len())
                && name.contains('.')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
                && !name.starts_with('.')
                && !name.ends_with('.')
        };
        if self.login_program.as_ref().is_some_and(|program| {
            program.is_empty()
                || program.len() > 64
                || program.starts_with('.')
                || !program
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        }) {
            return Err(AcpAgentError::LoginProgram);
        }
        if self.hosts.len() > 64 || !self.hosts.iter().all(host_ok) {
            return Err(AcpAgentError::Hosts);
        }
        Ok(())
    }

    /// Whether `url` is an `https://` URL whose host matches one of this
    /// agent's configured vendor [`Self::hosts`] (exact case-insensitive match,
    /// or subdomain match for leading-dot entries like `.example.com`).
    pub fn host_allowed(&self, url: &str) -> bool {
        let Some(rest) = url.strip_prefix("https://") else {
            return false;
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') || authority.starts_with('[') {
            return false;
        }
        let host = authority
            .split(':')
            .next()
            .unwrap_or("")
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if host.is_empty() {
            return false;
        }
        self.hosts.iter().any(|allowed| {
            let allowed = allowed.trim_end_matches('.').to_ascii_lowercase();
            if let Some(suffix) = allowed.strip_prefix('.') {
                host == suffix || host.ends_with(&format!(".{suffix}"))
            } else {
                host == allowed
            }
        })
    }
}

/// Installation paths detected on the gateway host for a coding agent.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DetectedCodingAgent {
    /// Canonical executable path inside `runtime_root`, if a sandbox-safe
    /// installation was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    /// Canonical installation directory containing `executable` (and
    /// `adapter_script` when present) without exposing `$HOME` or state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_root: Option<String>,
    /// Canonical JavaScript entry point for Node-based agents, when needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_script: Option<String>,
    /// Short explanation when a candidate was skipped or nothing was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Interactive text sent to an in-progress ACP agent sign-in PTY (for example
/// a verification code, Enter, or a vendor prompt reply). Redacted in `Debug`
/// output and zeroized on drop so sensitive replies never linger or leak.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LoginInput(String);

impl LoginInput {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for LoginInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LoginInput(\"[redacted]\")")
    }
}

impl Drop for LoginInput {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Lifecycle phase of a gateway-managed ACP agent sign-in session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendLoginPhase {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// Snapshot of a gateway-managed sandboxed vendor sign-in session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendLoginState {
    pub session: Id,
    pub agent: String,
    pub phase: BackendLoginPhase,
    /// Bounded, ANSI-stripped, leak-redacted recent output from the login PTY.
    pub output: String,
    /// Deduplicated `https://` URLs detected in the login output, in order.
    #[serde(default)]
    pub urls: Vec<String>,
    /// Exit code reported by the vendor's sign-in program once finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Structured error detail if launching or running the sign-in failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorReport>,
    /// True when `StartBackendLogin` attached to an already-running session
    /// started by another caller rather than launching a new one.
    #[serde(default)]
    pub existing: bool,
}

/// A bundled description of a well-known ACP agent. Choosing one fills in
/// an [`AcpAgent`]; the user still installs the agent, gives its paths and
/// signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpAgentPreset {
    pub id: &'static str,
    pub label: &'static str,
    /// The program the vendor installs, looked up in the user's
    /// installation directory.
    pub program: &'static str,
    pub args: &'static [&'static str],
    /// See [`AcpAgent::login_program`].
    pub login_program: Option<&'static str>,
    pub login_args: &'static [&'static str],
    /// The vendor's sign-in and model hosts; see [`AcpAgent::hosts`].
    pub hosts: &'static [&'static str],
    /// The vendor's ACP or setup documentation.
    pub docs: &'static str,
    /// One line on the vendor terms that apply when Agent 206 drives it.
    pub terms: &'static str,
}

impl AcpAgentPreset {
    pub fn agent(&self) -> AcpAgent {
        AcpAgent {
            id: self.id.to_owned(),
            label: self.label.to_owned(),
            args: self.args.iter().map(|arg| (*arg).to_owned()).collect(),
            login_program: self.login_program.map(str::to_owned),
            login_args: self
                .login_args
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect(),
            hosts: self.hosts.iter().map(|host| (*host).to_owned()).collect(),
        }
    }
    pub fn find(id: &str) -> Option<&'static Self> {
        ACP_AGENT_PRESETS.iter().find(|preset| preset.id == id)
    }

    /// Upgrade an unmodified saved preset host list when newer vendor endpoints
    /// are added to the bundled preset, while preserving any user-customized
    /// host list untouched. Returns `true` if `agent.hosts` was updated.
    pub fn upgrade_legacy_hosts(agent: &mut AcpAgent) -> bool {
        if agent.id == "antigravity"
            && agent.hosts.len() == GOOGLE_HOSTS.len()
            && agent
                .hosts
                .iter()
                .zip(GOOGLE_HOSTS)
                .all(|(saved, legacy)| saved == legacy)
        {
            agent.hosts = ANTIGRAVITY_HOSTS.iter().map(|h| (*h).to_owned()).collect();
            return true;
        }
        false
    }
}

/// Google's sign-in and Code Assist endpoints for Gemini CLI (and the
/// original Antigravity preset list, retained for upgrading unmodified saved
/// Antigravity configurations).
const GOOGLE_HOSTS: &[&str] = &[
    "accounts.google.com",
    "oauth2.googleapis.com",
    "www.googleapis.com",
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
    "generativelanguage.googleapis.com",
];

/// Official Google Antigravity sign-in, orchestration, Code Assist, and
/// Vertex/Gemini endpoints required by `agy acp`.
const ANTIGRAVITY_HOSTS: &[&str] = &[
    "accounts.google.com",
    "oauth2.googleapis.com",
    "www.googleapis.com",
    "auth.cloud.google",
    "sts.googleapis.com",
    "antigravity.google",
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.sandbox.googleapis.com",
    "aicode.googleapis.com",
    "businessaicode.googleapis.com",
    "businessaicode.mtls.googleapis.com",
    ".rep.googleapis.com",
    "aiplatform.googleapis.com",
    "generativelanguage.googleapis.com",
    "storage.googleapis.com",
];

/// The major ACP agents. Docs links and terms are summarized in
/// `docs/acp-agents.md`, which cites the sources.
pub const ACP_AGENT_PRESETS: &[AcpAgentPreset] = &[
    AcpAgentPreset {
        id: "claude-code",
        label: "Claude Code",
        program: "claude-agent-acp",
        args: &[],
        login_program: Some("claude"),
        login_args: &[],
        hosts: &[
            "api.anthropic.com",
            "claude.ai",
            "platform.claude.com",
            "console.anthropic.com",
        ],
        docs: "https://github.com/agentclientprotocol/claude-agent-acp",
        terms: "Sign in with Claude Code (`claude`, then /login), installed beside the adapter; subscription use through the Agent SDK draws on the plan's Agent SDK allowance. Never share one sign-in between people.",
    },
    AcpAgentPreset {
        id: "codex",
        label: "Codex",
        program: "codex-acp",
        args: &[],
        login_program: Some("codex"),
        login_args: &["login"],
        hosts: &["api.openai.com", "chatgpt.com", "auth.openai.com"],
        docs: "https://github.com/zed-industries/codex-acp",
        terms: "Sign in with `codex login` in the same installation; ChatGPT plan or API key use stays under your own OpenAI account.",
    },
    AcpAgentPreset {
        id: "gemini",
        label: "Gemini CLI",
        program: "gemini",
        args: &["--acp"],
        login_program: None,
        login_args: &[],
        hosts: GOOGLE_HOSTS,
        docs: "https://geminicli.com/docs/",
        terms: "Google forbids other software from piggybacking on Gemini CLI's OAuth; Agent 206 only runs the real `gemini --acp` under your own sign-in.",
    },
    AcpAgentPreset {
        id: "antigravity",
        label: "Antigravity",
        program: "agy",
        args: &["acp"],
        login_program: None,
        login_args: &["acp", "--login"],
        hosts: ANTIGRAVITY_HOSTS,
        docs: "https://antigravity.google/docs/cli/acp",
        terms: "Google bans accounts that reach Antigravity quota through third-party tools or proxies; `agy acp` is Google's own ACP mode under your own sign-in.",
    },
    AcpAgentPreset {
        id: "copilot",
        label: "GitHub Copilot CLI",
        program: "copilot",
        args: &["--acp", "--stdio"],
        login_program: None,
        login_args: &["login"],
        hosts: &[
            "api.github.com",
            "github.com",
            ".githubcopilot.com",
            "copilot-proxy.githubusercontent.com",
        ],
        docs: "https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server",
        terms: "GitHub documents ACP for custom frontends; use is under your own Copilot plan and GitHub's terms.",
    },
    AcpAgentPreset {
        id: "cline",
        label: "Cline",
        program: "cline",
        args: &["--acp"],
        login_program: None,
        login_args: &["auth"],
        hosts: &["api.cline.bot", "app.cline.bot"],
        docs: "https://docs.cline.bot/usage/acp",
        terms: "Cline documents ACP for any client; use is under the account or API key you sign in with.",
    },
    AcpAgentPreset {
        id: "opencode",
        label: "OpenCode",
        program: "opencode",
        args: &["acp"],
        login_program: None,
        login_args: &["auth", "login"],
        hosts: &[],
        docs: "https://opencode.ai/docs/acp/",
        terms: "Open source; add the hosts of each model provider you sign it in to, whose own terms apply.",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_valid_and_unique() {
        let mut ids = std::collections::BTreeSet::new();
        for preset in ACP_AGENT_PRESETS {
            assert!(ids.insert(preset.id));
            assert_eq!(preset.agent().validate(), Ok(()));
            assert!(preset.docs.starts_with("https://"));
        }
    }

    #[test]
    fn invalid_agents_are_refused() {
        let mut agent = ACP_AGENT_PRESETS[0].agent();
        agent.id = "Bad ID".into();
        assert_eq!(agent.validate(), Err(AcpAgentError::Id));
        let mut agent = ACP_AGENT_PRESETS[0].agent();
        agent.label = " ".into();
        assert_eq!(agent.validate(), Err(AcpAgentError::Label));
        let mut agent = ACP_AGENT_PRESETS[0].agent();
        agent.args = vec!["a\nb".into()];
        assert_eq!(agent.validate(), Err(AcpAgentError::Arguments));
        for host in ["localhost", "a b.test", ".", "x.test.", "..x.test"] {
            let mut agent = ACP_AGENT_PRESETS[0].agent();
            agent.hosts = vec![host.into()];
            assert_eq!(agent.validate(), Err(AcpAgentError::Hosts), "{host}");
        }
    }

    #[test]
    fn login_input_redacts_debug_and_roundtrips_msgpack() {
        let secret = format!("code-{}", Id::new_v4());
        let command = crate::Command::SendBackendLoginInput {
            session: Id::new_v4(),
            input: LoginInput::new(secret.clone()),
        };
        let debug = format!("{command:?}");
        assert!(
            !debug.contains(&secret),
            "Debug leaked login input: {debug}"
        );
        assert!(debug.contains("[redacted]"));

        let bytes = rmp_serde::to_vec_named(&command).unwrap();
        let decoded: crate::Command = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded, command);

        let state = BackendLoginState {
            session: Id::new_v4(),
            agent: "antigravity".into(),
            phase: BackendLoginPhase::Running,
            output: "Open https://accounts.example.test/auth".into(),
            urls: vec!["https://accounts.example.test/auth".into()],
            exit_code: None,
            error: None,
            existing: false,
        };
        let reply = crate::Reply::BackendLogin(state);
        let bytes = rmp_serde::to_vec_named(&reply).unwrap();
        let decoded: crate::Reply = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded, reply);
    }

    #[test]
    fn acp_agent_host_allowed_matches_exact_and_wildcard_hosts() {
        let mut agent = ACP_AGENT_PRESETS[3].agent(); // Antigravity
        agent.hosts.push(".vendor.example".into());
        assert!(agent.host_allowed("https://accounts.google.com/o/oauth2/v2/auth"));
        assert!(agent.host_allowed("https://ACCOUNTS.GOOGLE.COM:443/login"));
        assert!(agent.host_allowed("https://auth.vendor.example/device"));
        assert!(agent.host_allowed("https://vendor.example/device"));
        assert!(!agent.host_allowed("https://evil-google.com/login"));
        assert!(!agent.host_allowed("https://notvendor.example/device"));
        assert!(!agent.host_allowed("http://accounts.google.com/login"));
        assert!(!agent.host_allowed("https://accounts.google.com@evil.test/login"));
    }

    #[test]
    fn antigravity_preset_includes_official_endpoints_and_upgrades_legacy_hosts() {
        let preset = AcpAgentPreset::find("antigravity").expect("antigravity preset");
        for host in [
            "antigravity.google",
            "aicode.googleapis.com",
            "businessaicode.googleapis.com",
            "aiplatform.googleapis.com",
            "daily-cloudcode-pa.sandbox.googleapis.com",
            ".rep.googleapis.com",
        ] {
            assert!(preset.hosts.contains(&host), "missing {host}");
        }

        // Exact unmodified legacy 6-host list upgrades automatically.
        let mut legacy = preset.agent();
        legacy.hosts = GOOGLE_HOSTS.iter().map(|h| (*h).to_owned()).collect();
        assert!(AcpAgentPreset::upgrade_legacy_hosts(&mut legacy));
        assert_eq!(
            legacy.hosts,
            ANTIGRAVITY_HOSTS
                .iter()
                .map(|h| (*h).to_owned())
                .collect::<Vec<_>>()
        );

        // User-customized host lists are preserved untouched.
        let mut custom = preset.agent();
        custom.hosts = vec!["accounts.google.com".into()];
        assert!(!AcpAgentPreset::upgrade_legacy_hosts(&mut custom));
        assert_eq!(custom.hosts, vec!["accounts.google.com".to_owned()]);
    }
}
