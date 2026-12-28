#![forbid(unsafe_code)]
#[cfg(target_arch = "wasm32")]
fn main() {
    dioxus::launch(a206_ui::App);
}
#[cfg(not(target_arch = "wasm32"))]
mod agents_cli;
#[cfg(not(target_arch = "wasm32"))]
mod doctor_cli;
#[cfg(not(target_arch = "wasm32"))]
mod drawn;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod environments_cli;
#[cfg(not(target_arch = "wasm32"))]
mod extension_cli;
#[cfg(not(target_arch = "wasm32"))]
mod folders_cli;
#[cfg(not(target_arch = "wasm32"))]
mod graph_cli;
#[cfg(not(target_arch = "wasm32"))]
mod localharness_cli;
#[cfg(not(target_arch = "wasm32"))]
mod messenger_cli;
#[cfg(not(target_arch = "wasm32"))]
mod ndjson_cli;
#[cfg(not(target_arch = "wasm32"))]
mod operations_cli;
#[cfg(not(target_arch = "wasm32"))]
mod peer_cli;
#[cfg(not(target_arch = "wasm32"))]
mod profiles_cli;
#[cfg(not(target_arch = "wasm32"))]
mod running_cli;
#[cfg(not(target_arch = "wasm32"))]
mod schedule_cli;
#[cfg(not(target_arch = "wasm32"))]
mod search_cli;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod setup_cli;
#[cfg(not(target_arch = "wasm32"))]
mod staffing_cli;
#[cfg(not(target_arch = "wasm32"))]
mod teams_cli;
#[cfg(not(target_arch = "wasm32"))]
mod tickets_cli;
#[cfg(not(target_arch = "wasm32"))]
mod trigger_cli;
#[cfg(not(target_arch = "wasm32"))]
mod trust_cli;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod vault_cli;
#[cfg(not(target_arch = "wasm32"))]
mod native {
    use crate::drawn::Drawn;
    use a206_core::{
        ApprovalDecision, ApprovalRequest, BackendConfig, Capability, CodingBackend, Command, Mode,
        ModelSource, PromptAnswer, ProviderPreset, Reply, ToolBudget, ToolPermission,
    };
    use clap::{Parser, Subcommand};
    use std::path::PathBuf;
    #[derive(Parser)]
    #[command(
        name = "agent206",
        version,
        about = "Agent 206 — your work, your agents"
    )]
    struct Args {
        #[arg(long, global = true)]
        data_dir: Option<PathBuf>,
        /// Reach the gateway at this SSH endpoint for this one command.
        #[arg(long, global = true)]
        remote: Option<String>,
        /// Use the profile's gateway with this name (see `gateway list`)
        /// instead of its default gateway.
        #[arg(long, global = true)]
        gateway: Option<String>,
        #[command(subcommand)]
        command: Option<Action>,
    }
    #[derive(Subcommand)]
    enum Action {
        Providers {
            #[command(subcommand)]
            command: ProviderAction,
        },
        Backend {
            #[command(subcommand)]
            command: BackendAction,
        },
        /// Launch the primary desktop client.
        Desktop {
            #[command(flatten)]
            drawn: Drawn,
        },
        /// Launch the shared terminal client.
        #[command(visible_alias = "ui")]
        Tui,
        /// Search Hugging Face Hub for GGUF models, list a repository's files and download one into a configured Joshua instance.
        Hub {
            #[command(subcommand)]
            command: HubAction,
        },
        /// Serve the Agent Client Protocol (ACP v1) over stdio.
        /// Without a thread ID, serves full multi-session ACP; with a thread ID,
        /// binds the editor strictly to that single existing conversation.
        Acp {
            thread: Option<uuid::Uuid>,
        },
        /// Bridge the optional local harness `protojson` protocol (`INT-019`) to
        /// the gateway over framed stdio or an authenticated loopback WebSocket.
        Localharness(crate::localharness_cli::LocalHarnessArgs),
        Mcp {
            thread: uuid::Uuid,
            /// Permit this MCP session to edit only its bound conversation's title.
            #[arg(long)]
            allow_title_edit: bool,
        },
        /// Inspect and control configured MCP servers (add them with `settings --apply`).
        McpServers {
            #[command(subcommand)]
            command: McpServerAction,
        },
        /// Review and approve skills installed in the gateway's profile.
        Skills {
            #[command(subcommand)]
            command: SkillAction,
        },
        /// Manage the configured local or SSH gateway.
        Gateway {
            #[command(subcommand)]
            command: Option<GatewayAction>,
            #[arg(long)]
            stdio: bool,
            #[arg(long, hide = true)]
            daemon: bool,
            /// Serve a sealed environment's gateway; its pairing arrives on
            /// standard input.
            #[arg(long, hide = true, requires = "daemon")]
            sealed: bool,
            #[arg(long, hide = true, conflicts_with = "start")]
            no_start: bool,
            #[arg(long, hide = true)]
            start: bool,
        },
        /// Walk through first-run setup: the gateway, then this computer's
        /// vault, two-factor enrollment, gateway pairing and a first model
        /// provider account. Rerun to resume.
        #[cfg(unix)]
        Setup {
            /// Use a gateway on this computer.
            #[arg(long, conflicts_with = "ssh")]
            local: bool,
            /// Use an installed agent206 reached by OpenSSH: ssh://[user@]host[:port].
            #[arg(long)]
            ssh: Option<String>,
            /// Trust this SSH host key fingerprint after verifying it out of band.
            #[arg(long, requires = "ssh")]
            trust: Vec<String>,
            /// Do not offer authenticator enrollment.
            #[arg(long)]
            skip_totp: bool,
        },
        /// Check the profile, gateway, vault broker and provider accounts
        /// without starting or changing anything.
        Doctor {
            /// Print the report as TOML.
            #[arg(long)]
            toml: bool,
            /// Offer the repairs doctor can make (private permissions, model
            /// list refreshes) one by one, then check again.
            #[arg(long, conflicts_with = "toml")]
            repair: bool,
            /// With --repair, make every offered repair without asking.
            #[arg(long, requires = "repair")]
            yes: bool,
        },
        /// Preview, then apply with --apply, a reviewed import from another tool.
        #[cfg(unix)]
        Import {
            #[command(subcommand)]
            source: crate::setup_cli::ImportSource,
        },
        /// Configure chat service accounts that converse with threads.
        Messenger {
            #[command(subcommand)]
            command: crate::messenger_cli::MessengerAction,
        },
        /// Send messages to a conversation at set times.
        Schedule {
            #[command(subcommand)]
            command: crate::schedule_cli::ScheduleAction,
        },
        /// Show every conversation with a response in progress.
        Running,
        /// List the gateway's agents and any agent file that could not be
        /// used; or show, create, edit, disable, enable, delete or start one.
        Agents {
            #[command(subcommand)]
            command: Option<crate::agents_cli::AgentsAction>,
        },
        /// List which agents are staffed on which projects, with their grants
        /// and budgets there; or change one.
        Staffing {
            #[command(subcommand)]
            command: Option<crate::staffing_cli::StaffingAction>,
            /// List only this project's staffing: its ID or exact name.
            #[arg(long)]
            project: Option<String>,
        },
        /// List the folders agents may use outside a project, with who may
        /// use each and until when; or grant or revoke one.
        Folders {
            #[command(subcommand)]
            command: Option<crate::folders_cli::FoldersAction>,
        },
        /// Inspect and manage Workspace Trust (Restricted Mode) for projects
        /// and directory paths (AUTH-039).
        Trust {
            #[command(subcommand)]
            command: Option<crate::trust_cli::TrustAction>,
        },
        /// List the gateways paired with this one, pair one or unpair one.
        Peer {
            #[command(subcommand)]
            command: Option<crate::peer_cli::PeerAction>,
        },
        /// Show the agent profiles subagents can start from, and any profile
        /// file that could not be used.
        Profiles,
        /// Show the agent teams a conversation can start, and any team file
        /// that could not be used; or start one.
        Teams {
            #[command(subcommand)]
            command: Option<crate::teams_cli::TeamAction>,
        },
        /// Open, list, change and close tickets: work orders assigning agents
        /// or the user to a project's work.
        Ticket {
            #[command(subcommand)]
            command: crate::tickets_cli::TicketAction,
        },
        /// Add, list, change, fire and remove triggers: rules that open a
        /// ticket for an agent on a clock.
        Trigger {
            #[command(subcommand)]
            command: crate::trigger_cli::TriggerCommand,
        },
        /// List, show, save, enable, disable and delete decision graphs:
        /// procedures agents run step by step without a model request
        /// between steps.
        Graph {
            #[command(subcommand)]
            command: crate::graph_cli::GraphAction,
        },
        /// Agents' ticket queues.
        Agent {
            #[command(subcommand)]
            command: crate::tickets_cli::AgentAction,
        },
        /// Manage project goals and assigned work items.
        Work {
            #[command(subcommand)]
            command: crate::operations_cli::WorkAction,
        },
        /// List, add or remove the web search services the `web_search`
        /// tool may query.
        SearchServices {
            #[command(subcommand)]
            command: crate::search_cli::SearchAction,
        },
        /// Show gateway and workspace status without starting a service.
        Status,
        /// Export the current workspace snapshot as TOML.
        Snapshot,
        /// Stop the shared gateway (compatibility command).
        StopGateway,
        New {
            title: String,
            #[arg(long, default_value = "chat")]
            mode: String,
        },
        Chat {
            thread: uuid::Uuid,
            /// Message to send (required when --input-format is text; omit with --input-format stream-json).
            text: Option<String>,
            /// Attach a PNG, JPEG, GIF or WebP image of at most 2 MiB;
            /// repeat for up to four.
            #[arg(long = "image")]
            images: Vec<PathBuf>,
            /// How user turns are read: `text` (default positional TEXT) or
            /// `stream-json` (bounded NDJSON objects on stdin; requires `--output-format stream-json`).
            #[arg(long, value_enum, default_value_t = crate::ndjson_cli::InputFormat::Text)]
            input_format: crate::ndjson_cli::InputFormat,
            /// How output is written: `text` (default TOML reply) or
            /// `stream-json` (NDJSON lifecycle and delta events on stdout).
            #[arg(long, value_enum, default_value_t = crate::ndjson_cli::OutputFormat::Text)]
            output_format: crate::ndjson_cli::OutputFormat,
            /// Validate the final assistant response as JSON conforming to this
            /// JSON Schema file (max 256 KiB).
            #[arg(long, value_name = "PATH")]
            json_schema: Option<PathBuf>,
        },
        /// Add a message to a conversation's running native run; it is read
        /// before the run's next model request.
        Steer {
            thread: uuid::Uuid,
            text: String,
        },
        /// Hold a conversation's native run, and its subagents', before
        /// their next model round.
        Pause {
            thread: uuid::Uuid,
        },
        /// Let a paused conversation's runs continue.
        Resume {
            thread: uuid::Uuid,
        },
        Cancel {
            thread: uuid::Uuid,
        },
        /// Summarize a conversation's earlier messages now, keeping its
        /// latest turn; `cancel THREAD` stops it.
        Compact {
            thread: uuid::Uuid,
        },
        /// Inspect and set a conversation's tool permissions and budget.
        Tools {
            #[command(subcommand)]
            command: ToolAction,
        },
        /// Answer tool calls waiting for approval.
        Approvals {
            #[command(subcommand)]
            command: ApprovalAction,
        },
        /// Show the checklist a conversation's models keep with `plan_update`.
        Plan {
            thread: uuid::Uuid,
        },
        /// Show the provider-reported tokens and cost a conversation has
        /// used over all its runs, alone and with its subagents.
        Usage {
            thread: uuid::Uuid,
        },
        /// Answer questions agents asked with `ask_user`.
        Prompts {
            #[command(subcommand)]
            command: PromptAction,
        },
        /// Export settings as TOML, or apply a reviewed TOML configuration.
        Settings {
            #[arg(long)]
            apply: Option<PathBuf>,
        },
        RefreshModels {
            provider: uuid::Uuid,
        },
        /// Gateway activity newest first, without conversation and download
        /// progress notices; pass the last `sequence` printed as --before for
        /// the next page.
        Activity {
            #[arg(long)]
            before: Option<u64>,
            #[arg(long, default_value_t = 20)]
            limit: u32,
        },
        /// Find messages containing every word of QUERY, newest first.
        Search {
            query: String,
            #[arg(long, default_value_t = 20)]
            limit: u32,
        },
        /// Create project NAME with its workspace at ROOT on the gateway host.
        Project {
            name: String,
            root: PathBuf,
            /// Make ROOT, and any missing folders above it, if it does not exist.
            #[arg(long)]
            create: bool,
        },
        GitStatus {
            project: uuid::Uuid,
        },
        Document {
            project: uuid::Uuid,
            path: String,
        },
        Download {
            url: String,
            name: String,
            #[arg(long)]
            sha256: Option<String>,
            #[arg(long)]
            models_directory: bool,
        },
        /// Pause an active resumable download.
        DownloadPause {
            id: uuid::Uuid,
        },
        /// Resume a paused download.
        DownloadResume {
            id: uuid::Uuid,
        },
        /// Cancel a queued, running, or paused download.
        DownloadCancel {
            id: uuid::Uuid,
        },
        Events {
            #[arg(long, default_value_t = 0)]
            after: u64,
        },
        /// Inspect, grant and run extensions.
        Extension {
            #[command(subcommand)]
            command: crate::extension_cli::ExtensionAction,
        },
        #[command(hide = true)]
        ExtensionWorker,
        /// List, create, change, unlock, lock and delete sealed environments,
        /// whose keys this computer's main vault holds.
        #[cfg(unix)]
        Environments {
            #[command(subcommand)]
            command: crate::environments_cli::EnvironmentsAction,
        },
        /// A sealed environment's own window, started by `environments open`
        /// (ENV-030). Not for direct use.
        #[cfg(unix)]
        #[command(hide = true)]
        EnvironmentWindow {
            id: uuid::Uuid,
            #[arg(long)]
            gpui: bool,
            /// A lock started it, in place of the window it ended.
            #[arg(long)]
            after_lock: bool,
        },
        /// Manage the encrypted vault through its isolated broker.
        #[cfg(unix)]
        Vault {
            /// Act on this sealed environment's own vault instead of the
            /// main one; it must be unlocked (`agent206 environments
            /// unlock`). Step-up happens on the main vault.
            #[arg(long, value_name = "NAME")]
            environment: Option<String>,
            #[command(subcommand)]
            command: crate::vault_cli::VaultAction,
        },
        /// Serve the shared web client. By default only this computer can
        /// open it, through a one-time link; `--listen` opens it to other
        /// devices over HTTPS with sign-in by the vault's authenticator.
        Web {
            #[arg(long)]
            static_dir: PathBuf,
            /// Loopback port.
            #[arg(long, default_value_t = 8206, conflicts_with = "listen")]
            port: u16,
            /// Address and port to serve other devices on, such as 0.0.0.0:8443.
            #[arg(long, requires = "names")]
            listen: Option<std::net::SocketAddr>,
            /// A host name or IP address other devices use to reach this
            /// server; repeat for several. Requests for other names are refused.
            #[arg(long = "name", requires = "listen")]
            names: Vec<String>,
            /// PEM certificate chain to serve instead of a generated self-signed one.
            #[arg(long, requires_all = ["listen", "tls_key"])]
            tls_cert: Option<PathBuf>,
            /// PEM private key for `--tls-cert`.
            #[arg(long, requires_all = ["listen", "tls_cert"])]
            tls_key: Option<PathBuf>,
            /// Also serve the Antigravity Connect HTTP+JSON compatibility API
            /// (docs/cli.md). Off by default; with `--listen` it needs the
            /// same HTTPS sign-in as the web client.
            #[arg(long)]
            compat_antigravity: bool,
        },
        Render {
            output: PathBuf,
        },
    }
    #[derive(Subcommand)]
    enum ToolAction {
        /// List the tools a conversation could use and how each is permitted.
        List { thread: uuid::Uuid },
        /// Set one tool to allow, ask or deny; `unset` returns it to its default (allow if it only reads, otherwise ask).
        Permit {
            thread: uuid::Uuid,
            tool: String,
            permission: String,
        },
        /// Limit model rounds, tool calls and, optionally, tokens per run.
        Budget {
            thread: uuid::Uuid,
            #[arg(long)]
            rounds: u32,
            #[arg(long)]
            tool_calls: u32,
            /// Input plus output tokens per run, as the provider reports them.
            #[arg(long)]
            tokens: Option<u64>,
        },
    }
    #[derive(Subcommand)]
    enum ApprovalAction {
        /// Show the tool calls waiting for this conversation's user.
        List { thread: uuid::Uuid },
        /// Run one pending call; DIGEST must be the one `approvals list` showed.
        Approve {
            thread: uuid::Uuid,
            approval: uuid::Uuid,
            digest: String,
        },
        /// Refuse one pending call.
        Deny {
            thread: uuid::Uuid,
            approval: uuid::Uuid,
            digest: String,
        },
        /// Choose how often the conversation asks before tool calls you have
        /// not set: ask-always, ask-changes (the default), auto-edits,
        /// auto-commands or dont-ask.
        Mode { thread: uuid::Uuid, mode: String },
    }
    #[derive(Subcommand)]
    enum PromptAction {
        /// Show the questions waiting for this conversation's user.
        List { thread: uuid::Uuid },
        /// Pick a suggested answer; CHOICE counts from 1 in the listed order.
        Choose {
            thread: uuid::Uuid,
            prompt: uuid::Uuid,
            choice: std::num::NonZeroU32,
        },
        /// Answer in your own words, if the question allows it.
        Answer {
            thread: uuid::Uuid,
            prompt: uuid::Uuid,
            text: String,
        },
        /// Tell the agent you will not answer.
        Decline {
            thread: uuid::Uuid,
            prompt: uuid::Uuid,
        },
    }
    fn permission(value: &str) -> anyhow::Result<Option<ToolPermission>> {
        if value.eq_ignore_ascii_case("unset") {
            return Ok(None);
        }
        ToolPermission::ALL
            .into_iter()
            .find(|p| p.label().eq_ignore_ascii_case(value))
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("permission must be allow, ask, deny or unset"))
    }
    fn approval_mode(value: &str) -> anyhow::Result<a206_core::ApprovalMode> {
        use a206_core::ApprovalMode;
        Ok(match value.to_ascii_lowercase().as_str() {
            "ask-always" => ApprovalMode::AskAlways,
            "ask-changes" => ApprovalMode::AskChanges,
            "auto-edits" => ApprovalMode::AutoEdits,
            "auto-commands" => ApprovalMode::AutoCommands,
            "dont-ask" => ApprovalMode::DontAsk,
            _ => anyhow::bail!(
                "mode must be ask-always, ask-changes, auto-edits, auto-commands or dont-ask"
            ),
        })
    }
    #[derive(Subcommand)]
    enum GatewayAction {
        /// Choose the gateway this profile connects to (required before first use).
        Setup {
            /// Use a gateway on this computer.
            #[arg(long, conflicts_with = "ssh", required_unless_present = "ssh")]
            local: bool,
            /// Use an installed agent206 reached by OpenSSH: ssh://[user@]host[:port].
            #[arg(long)]
            ssh: Option<String>,
            /// Trust this SSH host key fingerprint after verifying it out of band.
            #[arg(long, requires = "ssh")]
            trust: Vec<String>,
            /// Save it under this name beside the profile's other gateways.
            /// Without a name, it replaces the default gateway.
            #[arg(long)]
            name: Option<String>,
        },
        /// List the gateways this profile knows, the default first.
        List,
        /// Make the named gateway the profile's default.
        Default {
            name: String,
        },
        /// Remove a gateway that is not the default from this profile.
        Forget {
            name: String,
        },
        Status,
        Start,
        Stop,
        /// Restart the gateway. Waits for active runs and downloads to finish
        /// by default; pass `--now` to interrupt active work immediately.
        Restart {
            /// Interrupt active runs and downloads immediately instead of draining.
            #[arg(long)]
            now: bool,
        },
        /// Cancel a pending graceful restart and resume accepting new work.
        CancelRestart,
        Reconnect,
    }
    #[derive(Subcommand)]
    enum SkillAction {
        /// Show installed skills, whether each is approved, and problems.
        List {
            /// List the skills in this project's .agent206/skills folder
            /// instead of the profile's (project id or exact name).
            #[arg(long)]
            project: Option<String>,
        },
        /// Print a skill's SKILL.md for review, followed by its digest.
        Show {
            name: String,
            /// Review a skill of this project (id or exact name).
            #[arg(long)]
            project: Option<String>,
        },
        /// Approve the skill exactly as reviewed: pass the digest `show` printed.
        Enable {
            name: String,
            #[arg(long)]
            digest: String,
            /// Approve a skill of this project, for its conversations only
            /// (id or exact name).
            #[arg(long)]
            project: Option<String>,
        },
        /// Withdraw approval.
        Disable {
            name: String,
            /// Withdraw approval of a skill of this project (id or exact name).
            #[arg(long)]
            project: Option<String>,
        },
    }
    pub(crate) fn terminal_safe(text: &str) -> String {
        use std::fmt::Write as _;

        let mut safe = String::with_capacity(text.len());
        for character in text.chars() {
            if (character.is_control() && character != '\n')
                || matches!(
                    character,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
            {
                write!(safe, "\\u{{{:04X}}}", character as u32)
                    .expect("writing to a String cannot fail");
            } else {
                safe.push(character);
            }
        }
        safe
    }
    #[derive(Subcommand)]
    enum McpServerAction {
        /// Show each server's state, reported tools and last failure.
        List,
        /// Allow a server to start; its tools stay subject to thread grants.
        Enable { name: String },
        /// Stop a server and keep it from starting.
        Disable { name: String },
        /// Start an enabled server now and list its tools.
        Connect { name: String },
        /// Stop a server until it is connected again.
        Disconnect { name: String },
    }
    #[derive(Subcommand)]
    enum ProviderAction {
        Presets,
        Add {
            preset: String,
            #[arg(long)]
            endpoint: Option<String>,
            #[arg(long)]
            label: Option<String>,
            /// Saved vault credential name, never an API key.
            #[arg(long)]
            credential: Option<String>,
        },
    }
    #[derive(Subcommand)]
    enum BackendAction {
        /// List the bundled ACP agent presets, as TOML.
        Presets,
        Configure {
            /// native, codex, claude-agent or acp.
            kind: String,
            #[arg(long)]
            executable: String,
            #[arg(long)]
            runtime_root: String,
            #[arg(long)]
            adapter_script: Option<String>,
            /// Give the runtime the program directories, when its thread may execute.
            #[arg(long)]
            program_directories: bool,
            /// acp: the agent's ID, a preset's or a new one.
            #[arg(long)]
            agent: Option<String>,
            /// acp: the agent's name (a preset's by default).
            #[arg(long)]
            label: Option<String>,
            /// acp: an argument that starts its ACP mode; replaces the preset's.
            #[arg(long = "arg", allow_hyphen_values = true)]
            args: Vec<String>,
            /// acp: the sign-in program beside the executable.
            #[arg(long)]
            login_program: Option<String>,
            /// acp: an argument that starts its sign-in; replaces the preset's.
            #[arg(long = "login-arg", allow_hyphen_values = true)]
            login_args: Vec<String>,
            /// acp: a host it may reach (a leading dot allows names under it);
            /// replaces the preset's.
            #[arg(long = "host")]
            hosts: Vec<String>,
        },
        /// Sign a configured ACP agent in to its vendor, in this terminal.
        /// Run it on the gateway's computer.
        Login { agent: String },
        Select {
            thread: uuid::Uuid,
            kind: String,
            /// acp: which configured agent.
            #[arg(long)]
            agent: Option<String>,
            #[arg(long)]
            read: bool,
            #[arg(long)]
            write: bool,
            #[arg(long)]
            execute: bool,
            /// Agent 206 backend only: read git history (git status, log, diff).
            #[arg(long)]
            git_read: bool,
            /// Agent 206 backend only: stage and commit (implies --git-read).
            #[arg(long)]
            git_write: bool,
            /// Agent 206 backend only: fetch from the network; commands may use it too.
            #[arg(long)]
            network: bool,
            /// Agent 206 backend only: no searching or reading the web, which
            /// is on otherwise (and with --network, always).
            #[arg(long)]
            no_web: bool,
        },
    }
    /// The bundled ACP agent presets, as TOML; they need no gateway.
    fn print_acp_presets() -> anyhow::Result<()> {
        #[derive(serde::Serialize)]
        struct Preset {
            id: &'static str,
            label: &'static str,
            program: &'static str,
            args: &'static [&'static str],
            login_program: Option<&'static str>,
            login_args: &'static [&'static str],
            hosts: &'static [&'static str],
            docs: &'static str,
            terms: &'static str,
        }
        #[derive(serde::Serialize)]
        struct Presets {
            acp_agents: Vec<Preset>,
        }
        let acp_agents = a206_core::ACP_AGENT_PRESETS
            .iter()
            .map(|p| Preset {
                id: p.id,
                label: p.label,
                program: p.program,
                args: p.args,
                login_program: p.login_program,
                login_args: p.login_args,
                hosts: p.hosts,
                docs: p.docs,
                terms: p.terms,
            })
            .collect();
        print!("{}", toml::to_string_pretty(&Presets { acp_agents })?);
        Ok(())
    }
    fn backend_kind(value: &str) -> anyhow::Result<CodingBackend> {
        match value {
            "native" => Ok(CodingBackend::Native),
            "codex" => Ok(CodingBackend::Codex),
            "claude-agent" => Ok(CodingBackend::ClaudeAgent),
            "acp" => Ok(CodingBackend::Acp),
            _ => anyhow::bail!("choose native, codex, claude-agent or acp"),
        }
    }
    #[derive(Subcommand)]
    enum HubAction {
        /// List available OpenFace HTTPS catalog mirrors.
        Mirrors,
        /// Search Hugging Face or OpenFace for GGUF repositories.
        Search {
            query: String,
            #[arg(long, default_value_t = 20)]
            limit: u16,
            /// Model source: `huggingface` or `openface`.
            #[arg(long, default_value = "huggingface")]
            source: String,
            /// Optional OpenFace mirror URL (defaults to https://us.mirror.openface.co).
            #[arg(long)]
            mirror: Option<String>,
        },
        /// List GGUF files (quantizations, sizes, SHA-256) in a repository.
        Files {
            repo_id: String,
            /// Model source: `huggingface` or `openface`.
            #[arg(long, default_value = "huggingface")]
            source: String,
            /// Optional OpenFace mirror URL.
            #[arg(long)]
            mirror: Option<String>,
        },
        /// Download one or more verified GGUF files (or split shards) into a Joshua instance's model directory.
        Download {
            instance: String,
            repo_id: String,
            #[arg(required = true)]
            file_paths: Vec<String>,
            /// Model source: `huggingface` or `openface`.
            #[arg(long, default_value = "huggingface")]
            source: String,
            /// Optional OpenFace mirror URL.
            #[arg(long)]
            mirror: Option<String>,
            /// Optional label for a multi-chunk download group.
            #[arg(long)]
            label: Option<String>,
        },
    }
    async fn joshua_instance_id(
        client: &a206_runtime::client::Client,
        selector: &str,
    ) -> anyhow::Result<uuid::Uuid> {
        let instances = match client.call(Command::Snapshot).await? {
            Reply::Snapshot(snapshot) => snapshot.joshua_instances,
            Reply::Error(report) => return Err(report.into()),
            _ => anyhow::bail!("gateway did not list Joshua instances"),
        };
        if let Ok(id) = selector.parse::<uuid::Uuid>() {
            if instances.iter().any(|i| i.config.id == id) {
                return Ok(id);
            }
            anyhow::bail!("no Joshua instance has the id \"{id}\"");
        }
        let matches: Vec<_> = instances
            .iter()
            .filter(|i| i.config.name.eq_ignore_ascii_case(selector))
            .collect();
        match matches.as_slice() {
            [one] => Ok(one.config.id),
            [] => anyhow::bail!("no Joshua instance has the id or name \"{selector}\""),
            _ => anyhow::bail!("multiple Joshua instances match \"{selector}\"; pass the id"),
        }
    }
    /// The project `selector` names: an existing project's id, or the exact
    /// name of exactly one project.
    pub(crate) async fn project_id(
        client: &a206_runtime::client::Client,
        selector: &str,
    ) -> anyhow::Result<uuid::Uuid> {
        let projects = match client.call(Command::Snapshot).await? {
            Reply::Snapshot(snapshot) => snapshot.projects,
            Reply::Error(report) => return Err(report.into()),
            _ => anyhow::bail!("gateway did not list projects"),
        };
        select_project(&projects, selector)
    }
    /// The project in `projects` that `selector` names. An existing
    /// project's id wins over a project named like an id; otherwise the name
    /// must match exactly one project.
    pub(crate) fn select_project(
        projects: &[a206_core::Project],
        selector: &str,
    ) -> anyhow::Result<uuid::Uuid> {
        if let Ok(id) = selector.parse::<uuid::Uuid>()
            && projects.iter().any(|project| project.id == id)
        {
            return Ok(id);
        }
        let mut named = projects.iter().filter(|project| project.name == selector);
        match (named.next(), named.next()) {
            (Some(project), None) => Ok(project.id),
            (None, _) => match selector.parse::<uuid::Uuid>() {
                // An id that no project owns: say so, so a mistyped id is not
                // reported as a missing name.
                Ok(_) => anyhow::bail!("no project has the id \"{selector}\""),
                Err(_) => anyhow::bail!("no project has the id or name \"{selector}\""),
            },
            (Some(_), Some(_)) => {
                anyhow::bail!("several projects are named \"{selector}\"; pass the project's id")
            }
        }
    }
    /// The project id a `--project` option names, if one was given.
    async fn project_option(
        client: &a206_runtime::client::Client,
        selector: Option<String>,
    ) -> anyhow::Result<Option<uuid::Uuid>> {
        match selector {
            Some(selector) => Ok(Some(project_id(client, &selector).await?)),
            None => Ok(None),
        }
    }
    /// Settings that turn one MCP server on or off, leaving everything else as is.
    async fn mcp_server_enabled(
        client: &a206_runtime::client::Client,
        name: String,
        enabled: bool,
    ) -> anyhow::Result<Command> {
        let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await? else {
            anyhow::bail!("could not read settings");
        };
        let mut settings = snapshot.settings;
        settings
            .mcp_servers
            .iter_mut()
            .find(|server| server.name == name)
            .ok_or_else(|| {
                anyhow::anyhow!("no MCP server named {name}; add it with settings --apply")
            })?
            .enabled = enabled;
        Ok(Command::SaveSettings(Box::new(settings)))
    }
    /// Store each image with the gateway, which checks its format and size.
    /// The command that returns `tool` to its default. A gateway from before
    /// defaults (`GatewayInfo::tool_defaults` false) clears a setting with
    /// `SetToolPermission { permission: None }`; a current gateway reads that
    /// as Deny and resets with `ResetToolPermission`. Asked through the
    /// gateway status, which starts nothing, rather than a tool listing.
    async fn reset_tool(
        client: &a206_runtime::client::Client,
        thread: a206_core::Id,
        tool: String,
    ) -> anyhow::Result<Command> {
        let older = match client.call(Command::GatewayStatus).await?.into_result()? {
            Reply::Gateway(info) => !info.tool_defaults,
            _ => false,
        };
        Ok(if older {
            Command::SetToolPermission {
                thread,
                tool,
                permission: None,
            }
        } else {
            Command::ResetToolPermission { thread, tool }
        })
    }
    async fn stage_images(
        client: &a206_runtime::client::Client,
        paths: &[PathBuf],
    ) -> anyhow::Result<Vec<a206_core::ImageAttachment>> {
        anyhow::ensure!(
            paths.len() <= a206_core::MAX_IMAGES,
            "attach at most {} images",
            a206_core::MAX_IMAGES
        );
        use anyhow::Context;
        let mut staged = vec![];
        for path in paths {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| anyhow::anyhow!("{} has no usable file name", path.display()))?
                .to_owned();
            let size = std::fs::metadata(path)
                .with_context(|| format!("could not read {}", path.display()))?
                .len();
            anyhow::ensure!(
                size <= a206_core::MAX_IMAGE_BYTES as u64,
                "{} is larger than 2 MiB",
                path.display()
            );
            let data = std::fs::read(path)
                .with_context(|| format!("could not read {}", path.display()))?;
            match client
                .call(Command::StageImage { name, data })
                .await?
                .into_result()?
            {
                Reply::Image(image) => staged.push(image),
                _ => anyhow::bail!("unexpected reply while attaching {}", path.display()),
            }
        }
        Ok(staged)
    }
    fn default_root() -> anyhow::Result<PathBuf> {
        Ok(PathBuf::from(
            std::env::var_os("HOME")
                .ok_or_else(|| anyhow::anyhow!("HOME is not set; pass --data-dir"))?,
        )
        .join(".agent206"))
    }
    /// Structured diagnostics go to stderr (the daemon's `gateway.log`), except
    /// for the terminal client, whose screen owns the terminal. `AGENT206_LOG`
    /// takes `tracing` filter directives; the default records warnings.
    fn init_tracing(root: &std::path::Path, terminal_ui: bool) -> anyhow::Result<()> {
        use tracing_subscriber::EnvFilter;
        let filter =
            EnvFilter::try_from_env("AGENT206_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
        let builder = tracing_subscriber::fmt().with_env_filter(filter);
        if terminal_ui {
            std::fs::create_dir_all(root)?;
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let log = options.open(root.join("tui.log"))?;
            builder
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(log))
                .try_init()
        } else {
            builder.with_writer(std::io::stderr).try_init()
        }
        .map_err(|error| anyhow::anyhow!(error))
    }
    async fn setup(
        root: &std::path::Path,
        local: bool,
        ssh: Option<String>,
        trust: &[String],
        name: Option<&str>,
    ) -> anyhow::Result<()> {
        use a206_core::{GatewayProbe, GatewayTarget};
        use a206_runtime::connection;
        let target = match ssh {
            Some(endpoint) if !local => {
                let mut probe = connection::probe(root, &endpoint).await?;
                if let GatewayProbe::Unverified { keys } = &probe {
                    if !keys.iter().any(|key| trust.contains(&key.fingerprint)) {
                        println!("The host offers these keys:");
                        for key in keys {
                            println!("  {} {}", key.algorithm, key.fingerprint);
                        }
                        anyhow::bail!(
                            "verify a fingerprint with the server's administrator, then rerun with --trust <fingerprint>"
                        );
                    }
                    probe = connection::trust_fingerprints(root, &endpoint, trust).await?;
                }
                let GatewayProbe::Reachable { version } = probe else {
                    anyhow::bail!("the host key is still not trusted after recording it");
                };
                println!("Remote gateway: {version}");
                GatewayTarget::Ssh { endpoint }
            }
            _ => GatewayTarget::Local,
        };
        connection::save_target(root, name, target)?;
        match name {
            Some(name) => println!("Gateway {name} configured"),
            None => println!("Gateway configured"),
        }
        Ok(())
    }
    /// The web bridge still reaches one gateway for its whole run, by
    /// `--remote` or the default; a named gateway other than the default
    /// waits for it to switch between them as the desktop does.
    fn one_gateway(
        remote: Option<String>,
        gateway: Option<String>,
    ) -> anyhow::Result<Option<String>> {
        anyhow::ensure!(
            gateway.is_none(),
            "the web bridge uses the profile's default gateway; make it the default with `agent206 gateway default NAME`, or pass --remote"
        );
        Ok(remote)
    }
    /// `gateway setup`, `list`, `default` and `forget`: the profile's list of
    /// named gateways (GW-020).
    async fn profile_gateways(
        root: &std::path::Path,
        command: &GatewayAction,
    ) -> anyhow::Result<()> {
        use a206_runtime::connection;
        match command {
            GatewayAction::Setup {
                local,
                ssh,
                trust,
                name,
            } => setup(root, *local, ssh.clone(), trust, name.as_deref()).await,
            GatewayAction::List => {
                let Some(profile) = connection::load(root)? else {
                    println!("No gateway is set up; run `agent206 gateway setup`.");
                    return Ok(());
                };
                for (index, (name, target)) in profile.all().enumerate() {
                    let place = match target {
                        a206_core::GatewayTarget::Local => "on this computer".to_owned(),
                        a206_core::GatewayTarget::Ssh { endpoint } => endpoint.clone(),
                    };
                    let default = if index == 0 { "  (default)" } else { "" };
                    println!("{name}  {place}{default}");
                }
                Ok(())
            }
            GatewayAction::Default { name } => {
                connection::make_default(root, name)?;
                println!("{name} is now the default gateway");
                Ok(())
            }
            GatewayAction::Forget { name } => {
                connection::forget(root, name)?;
                println!("Removed gateway {name}");
                Ok(())
            }
            _ => anyhow::bail!("not a profile command"),
        }
    }
    fn shell_quote(arg: &str) -> String {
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
    fn cli_command_prefix(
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
    fn draining_status_notice(gateway: &a206_core::GatewayReport, cli: &str) -> Option<String> {
        let info = gateway.info.as_ref()?;
        let draining = gateway.pending_restart || info.accepting_work == Some(false);
        if !draining {
            return None;
        }
        let active = info.active_work();
        if gateway.pending_restart {
            Some(format!(
                "Note: gateway is draining for a pending restart ({active} active task(s)). Run `{cli} gateway cancel-restart` to cancel or `{cli} gateway restart --now` to restart immediately."
            ))
        } else {
            Some(format!(
                "Note: gateway is draining and not accepting new work ({active} active task(s)). Run `{cli} gateway restart` to complete restart or `{cli} gateway cancel-restart` to resume accepting work."
            ))
        }
    }

    pub fn run() -> anyhow::Result<()> {
        let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
        let args = Args::parse_from(&argv);
        let custom_data_dir = args.data_dir.clone();
        let root = args.data_dir.map(Ok).unwrap_or_else(default_root)?;
        anyhow::ensure!(
            args.gateway.is_none() || args.remote.is_none(),
            "choose one gateway: --gateway NAME or --remote ENDPOINT"
        );
        let action = args.command.unwrap_or(Action::Desktop {
            drawn: Drawn::default(),
        });
        // An environment's window writes no log: an unsealed file would hold
        // what its environment seals (ENV-004).
        #[cfg(unix)]
        let logged = !matches!(action, Action::EnvironmentWindow { .. });
        #[cfg(not(unix))]
        let logged = true;
        if logged {
            init_tracing(&root, matches!(action, Action::Tui))?;
        }
        match action {
            Action::Desktop { drawn } if drawn.by_gpui() => {
                #[cfg(feature = "gpui")]
                {
                    let target = a206_desktop::Target {
                        root,
                        remote: args.remote,
                        gateway: args.gateway,
                    };
                    a206_desktop::run(target, |error| {
                        crate::fail(&anyhow::Error::new(error).context("the desktop app did not start; `agent206 desktop --webview` opens the earlier one, and `agent206 web` serves a browser"))
                    });
                    Ok(())
                }
                #[cfg(not(feature = "gpui"))]
                {
                    anyhow::bail!("build with --features gpui")
                }
            }
            Action::Desktop { .. } => {
                #[cfg(feature = "desktop")]
                {
                    a206_ui::configure(root, args.remote, args.gateway);
                    dioxus::LaunchBuilder::desktop()
                        .with_cfg(a206_ui::desktop_config())
                        .launch(a206_ui::App);
                    Ok(())
                }
                #[cfg(not(feature = "desktop"))]
                {
                    anyhow::bail!("build with --features desktop")
                }
            }
            Action::Tui => {
                #[cfg(feature = "tui")]
                {
                    a206_ui::configure(root, args.remote, args.gateway);
                    a206_ui::configure_terminal();
                    dioxus_tui::launch(a206_ui::App)
                }
                #[cfg(not(feature = "tui"))]
                {
                    anyhow::bail!("build with --features tui")
                }
            }
            Action::Render { output } => {
                let mut dom = dioxus::prelude::VirtualDom::new(a206_ui::App);
                dom.rebuild_in_place();
                std::fs::write(output, dioxus_ssr::render(&dom))?;
                Ok(())
            }
            #[cfg(unix)]
            Action::Environments { command } => {
                // Environments live on this computer only (ENV-007).
                anyhow::ensure!(
                    args.gateway.is_none() && args.remote.is_none(),
                    "environments live on this computer only; run this without --gateway or --remote"
                );
                crate::environments_cli::run(&root, command)
            }
            #[cfg(unix)]
            Action::EnvironmentWindow {
                id,
                gpui: true,
                after_lock,
            } => {
                #[cfg(feature = "gpui")]
                {
                    a206_desktop::run_environment(root, id, after_lock, |error| {
                        crate::fail(&error.into())
                    });
                    Ok(())
                }
                #[cfg(not(feature = "gpui"))]
                {
                    let _ = (root, id, after_lock);
                    anyhow::bail!("build with --features gpui")
                }
            }
            #[cfg(unix)]
            Action::EnvironmentWindow {
                id, gpui: false, ..
            } => {
                #[cfg(feature = "desktop")]
                {
                    a206_ui::configure_environment(root, id);
                    dioxus::LaunchBuilder::desktop()
                        .with_cfg(a206_ui::desktop_config())
                        .launch(a206_ui::App);
                    Ok(())
                }
                #[cfg(not(feature = "desktop"))]
                {
                    let _ = (root, id);
                    anyhow::bail!("build with --features desktop")
                }
            }
            #[cfg(unix)]
            Action::Vault {
                environment,
                command,
            } => {
                // The vault CLI speaks to this computer's vault broker only.
                anyhow::ensure!(
                    args.gateway.is_none() && args.remote.is_none(),
                    "vault commands act on this computer's vault; run them on the gateway's host instead of passing --gateway or --remote"
                );
                crate::vault_cli::run(&root, environment, command)
            }
            Action::ExtensionWorker => {
                a206_extensions::worker::serve(std::io::stdin(), std::io::stdout())?;
                Ok(())
            }
            action => tokio::runtime::Runtime::new()?.block_on(async move {
                // Clients use --remote or the saved setup; never an implicit target.
                if let Action::Backend {
                    command: BackendAction::Presets,
                } = &action
                {
                    return print_acp_presets();
                }
                let selection = a206_runtime::connection::Selection {
                    remote: args.remote.clone(),
                    gateway: args.gateway.clone(),
                };
                let remote = || -> anyhow::Result<Option<String>> {
                    let target = a206_runtime::connection::require(&root, selection.clone())?;
                    Ok(target.remote().map(str::to_owned))
                };
                if let Action::Gateway {
                    command: Some(command @ (GatewayAction::Setup { .. }
                        | GatewayAction::List
                        | GatewayAction::Default { .. }
                        | GatewayAction::Forget { .. })),
                    ..
                } = &action
                {
                    anyhow::ensure!(
                        args.gateway.is_none() && args.remote.is_none(),
                        "gateway setup, list, default and forget change or read the profile itself; name a gateway with --name or as their argument, not --gateway or --remote"
                    );
                    return profile_gateways(&root, command).await;
                }
                if let Action::Doctor { toml, repair, yes } = action {
                    if repair {
                        return crate::doctor_cli::repair(&root, selection, yes).await;
                    }
                    return crate::doctor_cli::run(&root, selection, toml).await;
                }
                #[cfg(unix)]
                if let Action::Setup {
                    local,
                    ssh,
                    trust,
                    skip_totp,
                } = action
                {
                    anyhow::ensure!(
                        args.gateway.is_none(),
                        "setup prepares the default gateway; use `gateway setup --name` for another"
                    );
                    if local || ssh.is_some() {
                        setup(&root, local, ssh, &trust, None).await?;
                    }
                    crate::setup_cli::secure(&root, skip_totp).await?;
                    crate::setup_cli::provider(&root).await?;
                    // Setup succeeded; the report shows what is still open
                    // (such as provider accounts) without failing setup.
                    println!();
                    println!("Health checks:");
                    crate::doctor_cli::print(&crate::doctor_cli::report(&root, None).await?);
                    return Ok(());
                }
                #[cfg(unix)]
                if let Action::Import { source } = action {
                    return crate::setup_cli::import(&root, selection, source).await;
                }
                if matches!(action, Action::Status | Action::StopGateway) {
                    use a206_core::{GatewayAction as Control, GatewayPhase};
                    let controller =
                        a206_runtime::control::GatewayController::attach(root.clone(), remote()?);
                    let status = matches!(action, Action::Status);
                    let gateway = controller
                        .control(if status {
                            Control::Status
                        } else {
                            Control::Stop
                        })
                        .await?;
                    #[derive(serde::Serialize)]
                    struct SystemStatus {
                        client_build: &'static str,
                        #[serde(skip_serializing_if = "Option::is_none")]
                        gateway_outdated: Option<bool>,
                        #[serde(skip_serializing_if = "Option::is_none")]
                        gateway_draining: Option<bool>,
                        gateway: a206_core::GatewayReport,
                        #[serde(skip_serializing_if = "Option::is_none")]
                        workspace: Option<WorkspaceStatus>,
                    }
                    #[derive(serde::Serialize)]
                    struct WorkspaceStatus {
                        conversations: usize,
                        projects: usize,
                        providers: usize,
                        api_catalogs: usize,
                    }
                    let workspace = if status && gateway.phase == GatewayPhase::Running {
                        match controller.call(a206_core::Command::Snapshot).await? {
                            Reply::Snapshot(snapshot) => Some(WorkspaceStatus {
                                conversations: snapshot.threads.len(),
                                projects: snapshot.projects.len(),
                                providers: snapshot.settings.providers.len(),
                                api_catalogs: snapshot.catalogs.len(),
                            }),
                            Reply::Error(report) => return Err(report.into()),
                            _ => anyhow::bail!("gateway did not return workspace status"),
                        }
                    } else {
                        None
                    };
                    if status {
                        let gateway_outdated = gateway
                            .info
                            .as_ref()
                            .map(|info| info.is_outdated(a206_core::BUILD_ID));
                        let gateway_draining = gateway.info.as_ref().map(|info| {
                            gateway.pending_restart || info.accepting_work == Some(false)
                        });
                        print!(
                            "{}",
                            toml::to_string_pretty(&SystemStatus {
                                client_build: a206_core::BUILD_ID,
                                gateway_outdated,
                                gateway_draining,
                                gateway: gateway.clone(),
                                workspace,
                            })?
                        );
                        let cli = cli_command_prefix(
                            custom_data_dir.as_deref(),
                            args.gateway.as_deref(),
                            args.remote.as_deref(),
                        );
                        if gateway_outdated == Some(true) {
                            let running_build = gateway
                                .info
                                .as_ref()
                                .and_then(|info| info.build.as_deref())
                                .unwrap_or("unreported (older build)");
                            eprintln!(
                                "Note: gateway is running build {running_build}, while this client is {}. Run `{cli} gateway restart` when ready.",
                                a206_core::BUILD_ID
                            );
                        } else if gateway
                            .info
                            .as_ref()
                            .is_some_and(|info| info.executable_replaced)
                        {
                            eprintln!(
                                "Note: the running gateway's executable was replaced or removed on disk. Run `{cli} gateway restart` so sandboxes and agent sign-in can run."
                            );
                        }
                        if let Some(notice) = draining_status_notice(&gateway, &cli) {
                            eprintln!("{notice}");
                        }
                    } else {
                        print!("{}", toml::to_string_pretty(&gateway)?);
                    }
                    if let Some(error) = gateway.failure_report() {
                        return Err(error.into());
                    }
                    return Ok(());
                }
                if let Action::Gateway {
                    command,
                    stdio,
                    daemon,
                    sealed,
                    no_start,
                    start,
                } = action
                {
                    if let Some(action) = command {
                        use a206_core::{GatewayAction as Control, GatewayPhase};
                        anyhow::ensure!(
                            !stdio && !daemon && !no_start && !start,
                            "choose a gateway command or a transport mode"
                        );
                        let controller = a206_runtime::control::GatewayController::attach(
                            root.clone(),
                            remote()?,
                        );
                        // Status/reconnect/stop must not launch a missing gateway.
                        let (control_action, wait_for_drain) = match action {
                            GatewayAction::Setup { .. }
                            | GatewayAction::List
                            | GatewayAction::Default { .. }
                            | GatewayAction::Forget { .. } => {
                                anyhow::bail!("profile commands were not handled")
                            }
                            GatewayAction::Status => (Control::Status, false),
                            GatewayAction::Start => (Control::Start, false),
                            GatewayAction::Stop => (Control::Stop, false),
                            GatewayAction::Restart { now: true } => (Control::Restart, false),
                            GatewayAction::Restart { now: false } => {
                                (Control::RestartWhenIdle, true)
                            }
                            GatewayAction::CancelRestart => (Control::CancelRestart, false),
                            GatewayAction::Reconnect => (Control::Reconnect, false),
                        };
                        let mut report = controller.control(control_action).await?;
                        if wait_for_drain && report.pending_restart {
                            let active = report
                                .info
                                .as_ref()
                                .map(a206_core::GatewayInfo::active_work)
                                .unwrap_or(0);
                            eprintln!(
                                "Gateway is draining for restart ({active} active); waiting for background work to finish (Ctrl+C to stop waiting; gateway stays draining)..."
                            );
                            loop {
                                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                                report = controller.control(Control::Status).await?;
                                if !report.pending_restart || report.failure_report().is_some() {
                                    break;
                                }
                            }
                        }
                        print!("{}", toml::to_string_pretty(&report)?);
                        if let Some(error) = report.failure_report() {
                            return Err(error.into());
                        }
                        if report.phase == GatewayPhase::Offline {
                            anyhow::bail!("gateway is offline");
                        }
                        return Ok(());
                    }
                    return if daemon && sealed {
                        Ok(a206_runtime::service::sealed_daemon(&root).await?)
                    } else if daemon {
                        Ok(a206_runtime::service::daemon(&root, start).await?)
                    } else if stdio {
                        Ok(a206_runtime::service::stdio(&root, !no_start, start).await?)
                    } else {
                        anyhow::bail!("choose gateway start, stop, restart, status or reconnect")
                    };
                }
                if let Action::Web {
                    static_dir,
                    port,
                    listen,
                    names,
                    tls_cert,
                    tls_key,
                    compat_antigravity,
                } = action
                {
                    use a206_runtime::web::{Certificate, Exposure, NetworkOptions};
                    let exposure = match listen {
                        None => Exposure::Loopback { port },
                        Some(listen) => Exposure::Network(NetworkOptions {
                            listen,
                            names,
                            certificate: match (tls_cert, tls_key) {
                                (Some(cert), Some(key)) => Certificate::Files { cert, key },
                                _ => Certificate::Generated,
                            },
                        }),
                    };
                    // The bridge offers first-time setup to the browser itself.
                    return Ok(a206_runtime::web::serve_with(
                        root.clone(),
                        one_gateway(args.remote.clone(), args.gateway.clone())?,
                        static_dir,
                        exposure,
                        a206_runtime::web::Features {
                            antigravity_compat: compat_antigravity,
                        },
                    )
                    .await?);
                }
                if let Action::Localharness(lh_args) = action {
                    crate::localharness_cli::preflight(&root, &lh_args)?;
                    let client = a206_runtime::client::Client::start(root.clone(), remote()?);
                    return crate::localharness_cli::run(&root, client, lh_args).await;
                }
                let client = a206_runtime::client::Client::start(root.clone(), remote()?);
                if let Action::Acp { thread } = action {
                    return Ok(a206_runtime::acp::serve(client, thread).await?);
                }
                if let Action::Mcp {
                    thread,
                    allow_title_edit,
                } = action
                {
                    return Ok(a206_runtime::mcp::serve(client, thread, allow_title_edit).await?);
                }
                if let Action::Messenger { command } = action {
                    return crate::messenger_cli::run(&client, command).await;
                }
                if let Action::Schedule { command } = action {
                    return crate::schedule_cli::run(&client, command).await;
                }
                if let Action::Running = action {
                    return crate::running_cli::run(&client).await;
                }
                if let Action::Agents { command } = action {
                    return crate::agents_cli::run(&client, command).await;
                }
                if let Action::Staffing { command, project } = action {
                    return crate::staffing_cli::run(&client, command, project).await;
                }
                if let Action::Peer { command } = action {
                    return crate::peer_cli::run(&client, command).await;
                }
                if let Action::Folders { command } = action {
                    return crate::folders_cli::run(&client, command).await;
                }
                if let Action::Trust { command } = action {
                    return crate::trust_cli::run(&client, command).await;
                }
                if let Action::Profiles = action {
                    return crate::profiles_cli::run(&client).await;
                }
                if let Action::Teams { command } = action {
                    return crate::teams_cli::run(&client, command).await;
                }
                if let Action::Ticket { command } = action {
                    return crate::tickets_cli::run(&client, command).await;
                }
                if let Action::Trigger { command } = action {
                    return crate::trigger_cli::run(&client, command).await;
                }
                if let Action::Graph { command } = action {
                    return crate::graph_cli::run(&client, command).await;
                }
                if let Action::Agent { command } = action {
                    return crate::tickets_cli::agent(&client, command).await;
                }
                if let Action::Work { command } = action {
                    return crate::operations_cli::run(&client, command).await;
                }
                if let Action::SearchServices { command } = action {
                    return crate::search_cli::run(&client, command).await;
                }
                let command = match action {
                    Action::Providers {
                        command: ProviderAction::Presets,
                    } => {
                        let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await?
                        else {
                            anyhow::bail!("could not read settings");
                        };
                        #[derive(serde::Serialize)]
                        struct Presets {
                            providers: Vec<ProviderPreset>,
                        }
                        print!(
                            "{}",
                            toml::to_string_pretty(&Presets {
                                providers: snapshot.settings.provider_presets.effective()
                            })?
                        );
                        return Ok(());
                    }
                    Action::Providers {
                        command:
                            ProviderAction::Add {
                                preset,
                                endpoint,
                                label,
                                credential,
                            },
                    } => {
                        let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await?
                        else {
                            anyhow::bail!("could not read settings");
                        };
                        let preset = snapshot
                            .settings
                            .provider_presets
                            .effective()
                            .into_iter()
                            .find(|p| p.id == preset)
                            .ok_or_else(|| {
                                anyhow::anyhow!("unknown provider preset; run providers presets")
                            })?;
                        let mut settings = snapshot.settings;
                        let mut provider =
                            preset.configure(endpoint.unwrap_or_else(|| preset.base_url.clone()));
                        if let Some(label) = label {
                            provider.label = label;
                        }
                        provider.credential = credential;
                        settings.providers.push(provider);
                        Command::SaveSettings(Box::new(settings))
                    }
                    Action::Backend {
                        command:
                            BackendAction::Configure {
                                kind,
                                executable,
                                runtime_root,
                                adapter_script,
                                program_directories,
                                agent,
                                label,
                                args,
                                login_program,
                                login_args,
                                hosts,
                            },
                    } => {
                        let kind = backend_kind(&kind)?;
                        let agent = match (kind, agent) {
                            (CodingBackend::Acp, Some(id)) => {
                                let mut agent = match a206_core::AcpAgentPreset::find(&id) {
                                    Some(preset) => preset.agent(),
                                    None => a206_core::AcpAgent {
                                        label: label.clone().ok_or_else(|| {
                                            anyhow::anyhow!(
                                                "{id} is not a preset; give it a --label"
                                            )
                                        })?,
                                        id,
                                        args: vec![],
                                        login_program: None,
                                        login_args: vec![],
                                        hosts: vec![],
                                    },
                                };
                                if let Some(label) = label {
                                    agent.label = label;
                                }
                                if !args.is_empty() {
                                    agent.args = args;
                                }
                                if login_program.is_some() {
                                    agent.login_program = login_program;
                                }
                                if !login_args.is_empty() {
                                    agent.login_args = login_args;
                                }
                                if !hosts.is_empty() {
                                    agent.hosts = hosts;
                                }
                                Some(agent)
                            }
                            (CodingBackend::Acp, None) => {
                                anyhow::bail!("name the agent with --agent; see backend presets")
                            }
                            (_, None) => None,
                            (_, Some(_)) => anyhow::bail!("--agent is only for acp"),
                        };
                        let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await?
                        else {
                            anyhow::bail!("could not read settings");
                        };
                        let mut settings = snapshot.settings;
                        let id = agent.as_ref().map(|agent| agent.id.clone());
                        settings
                            .backends
                            .retain(|b| !b.serves(kind, id.as_deref()));
                        settings.backends.push(BackendConfig {
                            kind,
                            executable,
                            runtime_root,
                            adapter_script,
                            program_directories,
                            agent,
                        });
                        Command::SaveSettings(Box::new(settings))
                    }
                    Action::Backend {
                        command:
                            BackendAction::Select {
                                thread,
                                kind,
                                agent,
                                read,
                                write,
                                execute,
                                git_read,
                                git_write,
                                network,
                                no_web,
                            },
                    } => {
                        let backend = backend_kind(&kind)?;
                        let web = backend == CodingBackend::Native && !no_web;
                        let capabilities = [
                            (read || write, Capability::ReadWorkspace),
                            (write, Capability::WriteWorkspace),
                            (execute, Capability::Execute),
                            (git_read || git_write, Capability::GitRead),
                            (git_write, Capability::GitWrite),
                            (network, Capability::Network),
                            (web || network, Capability::Web),
                        ]
                        .into_iter()
                        .filter_map(|(allowed, capability)| allowed.then_some(capability))
                        .collect();
                        match (backend, agent) {
                            (CodingBackend::Acp, Some(agent)) => Command::SetAcpAgent {
                                thread,
                                agent,
                                capabilities,
                            },
                            (CodingBackend::Acp, None) => {
                                anyhow::bail!("name the agent with --agent")
                            }
                            (backend, None) => Command::SetBackend {
                                thread,
                                backend,
                                capabilities,
                            },
                            (_, Some(_)) => anyhow::bail!("--agent is only for acp"),
                        }
                    }
                    Action::Backend {
                        command: BackendAction::Presets,
                    } => {
                        print_acp_presets()?;
                        return Ok(());
                    }
                    Action::Backend {
                        command: BackendAction::Login { agent },
                    } => {
                        anyhow::ensure!(
                            remote()?.is_none(),
                            "sign in on the gateway's computer: its agents keep their sign-in there"
                        );
                        let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await?
                        else {
                            anyhow::bail!("could not read settings");
                        };
                        let backend = snapshot
                            .settings
                            .backends
                            .iter()
                            .find(|b| b.serves(CodingBackend::Acp, Some(&agent)))
                            .ok_or_else(|| {
                                anyhow::anyhow!("configure {agent} first: backend configure acp")
                            })?;
                        let status = a206_runtime::backends::login(&root, backend).await?;
                        anyhow::ensure!(status.success(), "the agent's sign-in ended with {status}");
                        println!("{agent} sign-in finished");
                        return Ok(());
                    }
                    Action::Skills { command } => match command {
                        SkillAction::List { project } => {
                            #[derive(serde::Serialize)]
                            struct Skills {
                                skills: Vec<a206_core::SkillSummary>,
                            }
                            let command = match project_option(&client, project).await? {
                                Some(project) => Command::ProjectSkills { project },
                                None => Command::Skills,
                            };
                            match client.call(command).await? {
                                Reply::Skills(skills) => {
                                    print!("{}", toml::to_string_pretty(&Skills { skills })?);
                                    return Ok(());
                                }
                                Reply::Error(report) => return Err(report.into()),
                                _ => anyhow::bail!("gateway did not list skills"),
                            }
                        }
                        SkillAction::Show { name, project } => {
                            let project = project_option(&client, project).await?;
                            let command = match project {
                                Some(project) => Command::ReadProjectSkill { project, name },
                                None => Command::ReadSkill { name },
                            };
                            match client.call(command).await? {
                                Reply::Skill(skill) => {
                                    print!("{}", terminal_safe(&skill.text));
                                    for file in &skill.files {
                                        println!(
                                            "\n--- {} ({} bytes) ---",
                                            terminal_safe(&file.path),
                                            file.bytes
                                        );
                                        match &file.text {
                                            Some(text) => println!("{}", terminal_safe(text)),
                                            None => println!("Binary content: not inspected by the text audit."),
                                        }
                                    }
                                    let audit = &skill.audit;
                                    if !audit.is_clean() {
                                        eprintln!("\nCheck before approving; the audit matched:");
                                        for finding in &audit.findings {
                                            if let a206_core::AuditLocation::Line(line) =
                                                finding.location
                                            {
                                                eprintln!("  line {line}: {}", finding.rule.label());
                                            } else if let a206_core::AuditLocation::File { path, line } = &finding.location {
                                                eprintln!("  {}{}: {}", terminal_safe(path), line.map(|line| format!(":{line}")).unwrap_or_default(), finding.rule.label());
                                            }
                                        }
                                        if audit.more > 0 {
                                            eprintln!("  and {} more", audit.more);
                                        }
                                    }
                                    eprintln!(
                                        "\nTo approve exactly this package: agent206 skills enable {} --digest {}{}",
                                        skill.name,
                                        skill.digest,
                                        project
                                            .map(|project| format!(" --project {project}"))
                                            .unwrap_or_default()
                                    );
                                    return Ok(());
                                }
                                Reply::Error(report) => return Err(report.into()),
                                _ => anyhow::bail!("gateway did not return the skill"),
                            }
                        }
                        SkillAction::Enable {
                            name,
                            digest,
                            project,
                        } => match project_option(&client, project).await? {
                            Some(project) => Command::SetProjectSkillEnabled {
                                project,
                                name,
                                enabled: true,
                                digest: Some(digest),
                            },
                            None => Command::SetSkillEnabled {
                                name,
                                enabled: true,
                                digest: Some(digest),
                            },
                        },
                        SkillAction::Disable { name, project } => {
                            match project_option(&client, project).await? {
                                Some(project) => Command::SetProjectSkillEnabled {
                                    project,
                                    name,
                                    enabled: false,
                                    digest: None,
                                },
                                None => Command::SetSkillEnabled {
                                    name,
                                    enabled: false,
                                    digest: None,
                                },
                            }
                        }
                    },
                    Action::McpServers { command } => match command {
                        McpServerAction::List => {
                            let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await?
                            else {
                                anyhow::bail!("could not read MCP server status");
                            };
                            #[derive(serde::Serialize)]
                            struct Servers {
                                servers: Vec<a206_core::McpServerStatus>,
                            }
                            print!(
                                "{}",
                                toml::to_string_pretty(&Servers {
                                    servers: snapshot.mcp_servers
                                })?
                            );
                            return Ok(());
                        }
                        McpServerAction::Enable { name } => {
                            mcp_server_enabled(&client, name, true).await?
                        }
                        McpServerAction::Disable { name } => {
                            mcp_server_enabled(&client, name, false).await?
                        }
                        McpServerAction::Connect { name } => Command::ConnectMcpServer { name },
                        McpServerAction::Disconnect { name } => {
                            Command::DisconnectMcpServer { name }
                        }
                    },
                    Action::Hub { command } => match command {
                        HubAction::Mirrors => Command::ListOpenFaceMirrors,
                        HubAction::Search {
                            query,
                            limit,
                            source,
                            mirror,
                        } => {
                            let source = ModelSource::parse(&source).ok_or_else(|| {
                                anyhow::anyhow!(
                                    "unknown model source '{source}' (use huggingface or openface)"
                                )
                            })?;
                            Command::SearchModelSource {
                                source,
                                query,
                                limit,
                                mirror,
                            }
                        }
                        HubAction::Files {
                            repo_id,
                            source,
                            mirror,
                        } => {
                            let source = ModelSource::parse(&source).ok_or_else(|| {
                                anyhow::anyhow!(
                                    "unknown model source '{source}' (use huggingface or openface)"
                                )
                            })?;
                            Command::ListModelSourceFiles {
                                source,
                                repo_id,
                                mirror,
                            }
                        }
                        HubAction::Download {
                            instance,
                            repo_id,
                            file_paths,
                            source,
                            mirror,
                            label,
                        } => {
                            let source = ModelSource::parse(&source).ok_or_else(|| {
                                anyhow::anyhow!(
                                    "unknown model source '{source}' (use huggingface or openface)"
                                )
                            })?;
                            let instance_id = joshua_instance_id(&client, &instance).await?;
                            Command::DownloadModelFiles {
                                instance_id,
                                source,
                                repo_id,
                                file_paths,
                                group_label: label,
                                mirror,
                            }
                        }
                    },
                    Action::Snapshot => Command::Snapshot,
                    Action::New { title, mode } => Command::CreateThread {
                        title,
                        mode: Mode::ALL
                            .into_iter()
                            .find(|m| m.label().eq_ignore_ascii_case(&mode))
                            .ok_or_else(|| anyhow::anyhow!("unknown mode"))?,
                    },
                    Action::Chat {
                        thread,
                        text,
                        images,
                        input_format,
                        output_format,
                        json_schema,
                    } => {
                        if input_format == crate::ndjson_cli::InputFormat::Text
                            && output_format == crate::ndjson_cli::OutputFormat::Text
                            && json_schema.is_none()
                        {
                            let text = text.ok_or_else(|| {
                                anyhow::anyhow!(
                                    "TEXT is required unless --input-format stream-json is used"
                                )
                            })?;
                            Command::Send {
                                thread,
                                text,
                                attachments: vec![],
                                images: stage_images(&client, &images).await?,
                            }
                        } else {
                            let images_to_stage = images.clone();
                            crate::ndjson_cli::run_chat(
                                &client,
                                crate::ndjson_cli::ChatOptions {
                                    thread,
                                    text,
                                    images,
                                    input_format,
                                    output_format,
                                    json_schema,
                                },
                                stage_images(&client, &images_to_stage),
                            )
                            .await?;
                            return Ok(());
                        }
                    }
                    Action::Steer { thread, text } => Command::Steer { thread, text },
                    Action::Pause { thread } => Command::PauseRun { thread },
                    Action::Resume { thread } => Command::ResumeRun { thread },
                    Action::Cancel { thread } => Command::CancelRun { thread },
                    Action::Compact { thread } => Command::CompactThread { thread },
                    Action::Tools { command } => match command {
                        ToolAction::List { thread } => Command::ListTools { thread },
                        ToolAction::Permit {
                            thread,
                            tool,
                            permission: value,
                        } => match permission(&value)? {
                            Some(permission) => Command::SetToolPermission {
                                thread,
                                tool,
                                permission: Some(permission),
                            },
                            None => reset_tool(&client, thread, tool).await?,
                        },
                        ToolAction::Budget {
                            thread,
                            rounds,
                            tool_calls,
                            tokens,
                        } => Command::SetToolBudget {
                            thread,
                            budget: ToolBudget {
                                rounds,
                                tool_calls,
                                tokens,
                            },
                        },
                    },
                    Action::Plan { thread } => {
                        let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await? else {
                            anyhow::bail!("failed to read the conversation");
                        };
                        let thread = snapshot
                            .threads
                            .into_iter()
                            .find(|t| t.id == thread)
                            .ok_or_else(|| anyhow::anyhow!("conversation not found"))?;
                        #[derive(serde::Serialize)]
                        struct Plan {
                            steps: Vec<a206_core::PlanStep>,
                        }
                        print!(
                            "{}",
                            toml::to_string_pretty(&Plan { steps: thread.plan })?
                        );
                        return Ok(());
                    }
                    Action::Usage { thread } => {
                        let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await? else {
                            anyhow::bail!("failed to read the conversation");
                        };
                        let own = snapshot
                            .threads
                            .iter()
                            .find(|t| t.id == thread)
                            .ok_or_else(|| anyhow::anyhow!("conversation not found"))?
                            .usage_total
                            .clone();
                        #[derive(serde::Serialize)]
                        struct Totals {
                            conversation: a206_core::UsageTotal,
                            with_subagents: a206_core::UsageTotal,
                        }
                        print!(
                            "{}",
                            toml::to_string_pretty(&Totals {
                                conversation: own,
                                with_subagents: a206_core::UsageTotal::with_subagents(
                                    &snapshot.threads,
                                    thread
                                ),
                            })?
                        );
                        return Ok(());
                    }
                    Action::Approvals { command } => match command {
                        ApprovalAction::List { thread } => {
                            let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await?
                            else {
                                anyhow::bail!("failed to read the conversation");
                            };
                            let thread = snapshot
                                .threads
                                .into_iter()
                                .find(|t| t.id == thread)
                                .ok_or_else(|| anyhow::anyhow!("conversation not found"))?;
                            #[derive(serde::Serialize)]
                            struct Pending {
                                approvals: Vec<ApprovalRequest>,
                            }
                            print!(
                                "{}",
                                toml::to_string_pretty(&Pending {
                                    approvals: thread.approvals
                                })?
                            );
                            return Ok(());
                        }
                        ApprovalAction::Approve {
                            thread,
                            approval,
                            digest,
                        } => Command::ResolveApproval {
                            thread,
                            approval,
                            digest,
                            decision: ApprovalDecision::Approve,
                        },
                        ApprovalAction::Deny {
                            thread,
                            approval,
                            digest,
                        } => Command::ResolveApproval {
                            thread,
                            approval,
                            digest,
                            decision: ApprovalDecision::Deny,
                        },
                        ApprovalAction::Mode { thread, mode } => Command::SetApprovalMode {
                            thread,
                            mode: approval_mode(&mode)?,
                        },
                    },
                    Action::Prompts { command } => match command {
                        PromptAction::List { thread } => {
                            let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await?
                            else {
                                anyhow::bail!("failed to read the conversation");
                            };
                            let thread = snapshot
                                .threads
                                .into_iter()
                                .find(|t| t.id == thread)
                                .ok_or_else(|| anyhow::anyhow!("conversation not found"))?;
                            #[derive(serde::Serialize)]
                            struct Pending {
                                prompts: Vec<a206_core::UserPrompt>,
                            }
                            print!(
                                "{}",
                                toml::to_string_pretty(&Pending {
                                    prompts: thread.prompts
                                })?
                            );
                            return Ok(());
                        }
                        PromptAction::Choose {
                            thread,
                            prompt,
                            choice,
                        } => Command::AnswerPrompt {
                            thread,
                            prompt,
                            answer: PromptAnswer::Choice {
                                index: choice.get() - 1,
                            },
                        },
                        PromptAction::Answer {
                            thread,
                            prompt,
                            text,
                        } => Command::AnswerPrompt {
                            thread,
                            prompt,
                            answer: PromptAnswer::Text { text },
                        },
                        PromptAction::Decline { thread, prompt } => Command::AnswerPrompt {
                            thread,
                            prompt,
                            answer: PromptAnswer::Decline,
                        },
                    },
                    Action::Settings { apply: Some(path) } => {
                        Command::SaveSettings(Box::new(toml::from_str(&std::fs::read_to_string(path)?)?))
                    }
                    Action::Settings { apply: None } => {
                        if let Reply::Snapshot(snapshot) = client.call(Command::Snapshot).await? {
                            print!("{}", toml::to_string_pretty(&snapshot.settings)?);
                            return Ok(());
                        } else {
                            anyhow::bail!("failed to read settings");
                        }
                    }
                    Action::RefreshModels { provider } => Command::RefreshCatalog { provider },
                    Action::Search { query, limit } => Command::SearchMessages { query, limit },
                    Action::Activity { before, limit } => Command::Activity { before, limit },
                    Action::Project { name, root, create } => {
                        // Paths travel as text; say so here rather than lose
                        // the connection when the request cannot be encoded.
                        if root.to_str().is_none() {
                            anyhow::bail!(
                                "{} is not UTF-8; project folders must have UTF-8 paths",
                                root.display()
                            );
                        }
                        Command::CreateProject { name, root, create }
                    }
                    Action::GitStatus { project } => Command::GitStatus { project },
                    Action::Document { project, path } => Command::ReadDocument { project, path },
                    Action::Download {
                        url,
                        name,
                        sha256,
                        models_directory,
                    } => Command::Download {
                        url,
                        name,
                        sha256,
                        models_directory,
                    },
                    Action::DownloadPause { id } => Command::PauseDownload { id },
                    Action::DownloadResume { id } => Command::ResumeDownload { id },
                    Action::DownloadCancel { id } => Command::CancelDownload { id },
                    Action::Events { after } => Command::Events { after },
                    Action::Extension { command } => {
                        match crate::extension_cli::command(command)? {
                            Some(command) => command,
                            None => {
                                let Reply::Snapshot(snapshot) =
                                    client.call(Command::Snapshot).await?
                                else {
                                    anyhow::bail!("could not read extensions");
                                };
                                /// A listed package with what the pre-install
                                /// audit found in its text; bundled ones have none.
                                #[derive(serde::Serialize)]
                                struct Audited<T> {
                                    #[serde(flatten)]
                                    item: T,
                                    #[serde(skip_serializing_if = "Option::is_none")]
                                    audit: Option<a206_core::AuditReport>,
                                }
                                #[derive(serde::Serialize)]
                                struct Extensions {
                                    extensions: Vec<Audited<a206_core::PluginSummary>>,
                                    #[serde(skip_serializing_if = "Vec::is_empty")]
                                    proposals: Vec<Audited<a206_core::ExtensionProposal>>,
                                }
                                let extensions = snapshot
                                    .plugins
                                    .into_iter()
                                    .map(|item| Audited {
                                        audit: (item.source != a206_core::PluginSource::Bundled)
                                            .then(|| a206_audit::plugin(&item)),
                                        item,
                                    })
                                    .collect();
                                let proposals = snapshot
                                    .extension_proposals
                                    .into_iter()
                                    .map(|item| Audited {
                                        audit: Some(a206_audit::plugin(&item.summary)),
                                        item,
                                    })
                                    .collect();
                                print!(
                                    "{}",
                                    toml::to_string_pretty(&Extensions {
                                        extensions,
                                        proposals,
                                    })?
                                );
                                return Ok(());
                            }
                        }
                    }
                    _ => anyhow::bail!("unsupported command"),
                };
                match client.call(command).await? {
                    Reply::Error(report) => return Err(report.into()),
                    Reply::Text(text) => println!("{text}"),
                    Reply::Panel(view) => println!("{}", crate::extension_cli::render(&view)),
                    Reply::Ok => println!("OK"),
                    Reply::Messages(hits) => {
                        #[derive(serde::Serialize)]
                        struct Hits {
                            hits: Vec<a206_core::MessageHit>,
                        }
                        print!("{}", toml::to_string_pretty(&Hits { hits })?);
                    }
                    Reply::Activity(page) => print!("{}", toml::to_string_pretty(&page)?),
                    Reply::JoshuaInstance(inst) => print!("{}", toml::to_string_pretty(&inst)?),
                    Reply::HubModels(models) => {
                        #[derive(serde::Serialize)]
                        struct HubResults {
                            models: Vec<a206_core::HubModelSummary>,
                        }
                        print!("{}", toml::to_string_pretty(&HubResults { models })?);
                    }
                    Reply::HubFiles(files) => {
                        #[derive(serde::Serialize)]
                        struct HubFileList {
                            files: Vec<a206_core::HubGgufFile>,
                        }
                        print!("{}", toml::to_string_pretty(&HubFileList { files })?);
                    }
                    reply => println!("{}", toml::to_string_pretty(&reply)?),
                }
                Ok(())
            }),
        }
    }
    #[cfg(test)]
    pub(crate) fn parse_chat_args(
        argv: &[&str],
    ) -> Result<Option<crate::ndjson_cli::ChatOptions>, clap::Error> {
        let args = Args::try_parse_from(argv)?;
        Ok(match args.command {
            Some(Action::Chat {
                thread,
                text,
                images,
                input_format,
                output_format,
                json_schema,
            }) => Some(crate::ndjson_cli::ChatOptions {
                thread,
                text,
                images,
                input_format,
                output_format,
                json_schema,
            }),
            _ => None,
        })
    }
    #[cfg(test)]
    mod select_project_tests {
        use super::{select_project, terminal_safe};
        use a206_core::Project;
        fn project(name: &str) -> Project {
            Project {
                id: uuid::Uuid::new_v4(),
                name: name.into(),
                root: format!("/{}", uuid::Uuid::new_v4()),
                manager: uuid::Uuid::new_v4(),
            }
        }
        #[test]
        fn a_project_named_like_an_id_is_found_by_its_name() {
            let named = project(&uuid::Uuid::new_v4().to_string());
            let other = project("other");
            let projects = [named.clone(), other.clone()];
            assert_eq!(select_project(&projects, &named.name).unwrap(), named.id);
            assert_eq!(
                select_project(&projects, &other.id.to_string()).unwrap(),
                other.id
            );
            assert_eq!(select_project(&projects, "other").unwrap(), other.id);
            // An id no project has is not taken on trust.
            assert!(select_project(&projects, &uuid::Uuid::new_v4().to_string()).is_err());
            // An existing id wins over a name that spells it.
            let spelled = project(&other.id.to_string());
            let projects = [other.clone(), spelled];
            assert_eq!(
                select_project(&projects, &other.id.to_string()).unwrap(),
                other.id
            );
        }
        #[test]
        fn a_missing_id_is_reported_as_an_id() {
            let projects = [project("other")];
            let missing = uuid::Uuid::new_v4().to_string();
            let id_error = select_project(&projects, &missing).unwrap_err().to_string();
            assert_eq!(id_error, format!("no project has the id \"{missing}\""));
            let name_error = select_project(&projects, "absent").unwrap_err().to_string();
            assert_eq!(name_error, "no project has the id or name \"absent\"");
        }
        #[test]
        fn a_shared_name_is_refused() {
            let name = uuid::Uuid::new_v4().simple().to_string();
            let projects = [project(&name), project(&name)];
            assert!(select_project(&projects, &name).is_err());
        }
        #[test]
        fn skill_output_escapes_terminal_controls_and_bidi_overrides() {
            assert_eq!(
                terminal_safe("hello\n\u{001b}[31m\u{202e}world"),
                "hello\n\\u{001B}[31m\\u{202E}world"
            );
        }
        #[test]
        fn hub_cli_parses_search_and_files() {
            use super::{Action, Args, HubAction};
            use clap::Parser;
            let search =
                Args::try_parse_from(["agent206", "hub", "search", "gguf", "--limit", "5"])
                    .unwrap();
            assert!(matches!(
                search.command,
                Some(Action::Hub {
                    command: HubAction::Search { limit: 5, .. }
                })
            ));
            let files = Args::try_parse_from(["agent206", "hub", "files", "org/repo"]).unwrap();
            assert!(matches!(
                files.command,
                Some(Action::Hub {
                    command: HubAction::Files { .. }
                })
            ));
        }
        #[test]
        fn gateway_setup_takes_a_name_and_gateway_is_global() {
            use super::{Action, Args, GatewayAction};
            use clap::Parser;
            let status =
                Args::try_parse_from(["agent206", "gateway", "status", "--gateway", "lab"])
                    .unwrap();
            assert_eq!(status.gateway.as_deref(), Some("lab"));
            assert_eq!(status.remote, None);
            let setup =
                Args::try_parse_from(["agent206", "gateway", "setup", "--local", "--name", "home"])
                    .unwrap();
            assert!(matches!(
                setup.command,
                Some(Action::Gateway {
                    command: Some(GatewayAction::Setup { name: Some(name), local: true, .. }),
                    ..
                }) if name == "home"
            ));
        }
        #[test]
        fn gateway_restart_flags_parse_graceful_and_immediate_modes() {
            use super::{Action, Args, GatewayAction};
            use clap::Parser;
            let graceful = Args::try_parse_from(["agent206", "gateway", "restart"]).unwrap();
            assert!(matches!(
                graceful.command,
                Some(Action::Gateway {
                    command: Some(GatewayAction::Restart { now: false }),
                    ..
                })
            ));
            let immediate =
                Args::try_parse_from(["agent206", "gateway", "restart", "--now"]).unwrap();
            assert!(matches!(
                immediate.command,
                Some(Action::Gateway {
                    command: Some(GatewayAction::Restart { now: true }),
                    ..
                })
            ));
            let cancel = Args::try_parse_from(["agent206", "gateway", "cancel-restart"]).unwrap();
            assert!(matches!(
                cancel.command,
                Some(Action::Gateway {
                    command: Some(GatewayAction::CancelRestart),
                    ..
                })
            ));
        }
        #[test]
        fn int_019_localharness_cli_parses_stdio_and_ws_loopback_modes() {
            use super::{Action, Args};
            use clap::Parser;
            use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

            let default_mode = Args::try_parse_from(["agent206", "localharness"]).unwrap();
            assert!(matches!(
                default_mode.command,
                Some(Action::Localharness(ref a)) if !a.stdio && a.ws_loopback.is_none()
            ));

            let stdio_mode = Args::try_parse_from(["agent206", "localharness", "--stdio"]).unwrap();
            assert!(matches!(
                stdio_mode.command,
                Some(Action::Localharness(ref a)) if a.stdio && a.ws_loopback.is_none()
            ));

            let ws_default =
                Args::try_parse_from(["agent206", "localharness", "--ws-loopback"]).unwrap();
            assert!(matches!(
                ws_default.command,
                Some(Action::Localharness(ref a))
                    if !a.stdio
                        && a.ws_loopback
                            == Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            ));

            let ws_custom =
                Args::try_parse_from(["agent206", "localharness", "--ws-loopback", "[::1]:9410"])
                    .unwrap();
            assert!(matches!(
                ws_custom.command,
                Some(Action::Localharness(ref a))
                    if a.ws_loopback
                        == Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 9410))
            ));

            // `--stdio` and `--ws-loopback` are mutually exclusive.
            assert!(
                Args::try_parse_from(["agent206", "localharness", "--stdio", "--ws-loopback"])
                    .is_err()
            );
        }
        #[test]
        fn trust_cli_parses_list_allow_and_restrict() {
            use super::{Action, Args};
            use crate::trust_cli::TrustAction;
            use clap::Parser;
            let bare = Args::try_parse_from(["agent206", "trust"]).unwrap();
            assert!(matches!(
                bare.command,
                Some(Action::Trust { command: None })
            ));
            let list = Args::try_parse_from(["agent206", "trust", "list"]).unwrap();
            assert!(matches!(
                list.command,
                Some(Action::Trust {
                    command: Some(TrustAction::List)
                })
            ));
            let allow = Args::try_parse_from([
                "agent206",
                "trust",
                "allow",
                "/srv/repo",
                "--note",
                "audited",
            ])
            .unwrap();
            assert!(matches!(
                allow.command,
                Some(Action::Trust {
                    command: Some(TrustAction::Allow { target, note })
                }) if target == "/srv/repo" && note.as_deref() == Some("audited")
            ));
            let restrict =
                Args::try_parse_from(["agent206", "trust", "restrict", "my-project"]).unwrap();
            assert!(matches!(
                restrict.command,
                Some(Action::Trust {
                    command: Some(TrustAction::Restrict { target, note: None })
                }) if target == "my-project"
            ));
        }

        #[test]
        fn draining_status_notice_reports_draining_and_pending_restart() {
            let make = |accepting: Option<bool>, pending: bool, active_runs: usize| {
                let info: a206_core::GatewayInfo = serde_json::from_value(serde_json::json!({
                    "pid": 99,
                    "version": "0.1.0",
                    "protocol": 1,
                    "uptime_seconds": 10,
                    "data_dir": "/tmp",
                    "active_runs": active_runs,
                    "active_downloads": 0,
                    "accepting_work": accepting,
                    "model_sources": true,
                }))
                .unwrap();
                a206_core::GatewayReport::new(
                    "Local".into(),
                    a206_core::GatewayPhase::Running,
                    Some(info),
                    None,
                )
                .with_pending_restart(pending)
            };

            assert!(
                super::draining_status_notice(&make(Some(true), false, 0), "agent206").is_none()
            );
            let drain_msg = super::draining_status_notice(&make(Some(false), false, 2), "agent206")
                .expect("draining gateway must emit CLI notice");
            assert!(drain_msg.contains("not accepting new work"));
            assert!(drain_msg.contains("`agent206 gateway cancel-restart`"));

            let pending_msg =
                super::draining_status_notice(&make(Some(false), true, 1), "agent206")
                    .expect("pending restart must emit CLI notice");
            assert!(pending_msg.contains("pending restart"));
            assert!(pending_msg.contains("`agent206 gateway restart --now`"));

            let staging = super::cli_command_prefix(None, Some("staging"), None);
            assert_eq!(staging, "agent206 --gateway=staging");
            let staging_msg = super::draining_status_notice(&make(Some(false), true, 1), &staging)
                .expect("non-default gateway notice must preserve --gateway");
            assert!(staging_msg.contains("`agent206 --gateway=staging gateway cancel-restart`"));
            assert!(staging_msg.contains("`agent206 --gateway=staging gateway restart --now`"));

            let custom = super::cli_command_prefix(
                Some(std::path::Path::new("/tmp/it's a dir")),
                None,
                Some("ops@prod.example"),
            );
            assert_eq!(
                custom,
                "agent206 --data-dir='/tmp/it'\\''s a dir' --remote=ops@prod.example"
            );
            let custom_msg = super::draining_status_notice(&make(Some(false), false, 2), &custom)
                .expect("remote + custom data-dir notice must preserve shell-quoted flags");
            assert!(custom_msg.contains(
                "`agent206 --data-dir='/tmp/it'\\''s a dir' --remote=ops@prod.example gateway restart`"
            ));

            // Hyphen-prefixed gateway names and relative data dirs must stay attached with `=`
            // so Clap parses them as option values rather than flags.
            use clap::Parser;
            let hyphen_gw = super::cli_command_prefix(None, Some("-staging"), None);
            assert_eq!(hyphen_gw, "agent206 --gateway=-staging");
            let parsed_gw = super::Args::try_parse_from([
                "agent206",
                "--gateway=-staging",
                "gateway",
                "cancel-restart",
            ])
            .expect("attached hyphen-prefixed --gateway value must parse");
            assert_eq!(parsed_gw.gateway.as_deref(), Some("-staging"));

            let hyphen_dir =
                super::cli_command_prefix(Some(std::path::Path::new("-data")), None, None);
            assert_eq!(hyphen_dir, "agent206 --data-dir=-data");
            let parsed_dir =
                super::Args::try_parse_from(["agent206", "--data-dir=-data", "gateway", "restart"])
                    .expect("attached hyphen-prefixed --data-dir value must parse");
            assert_eq!(
                parsed_dir.data_dir.as_deref(),
                Some(std::path::Path::new("-data"))
            );
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
fn main() -> std::process::ExitCode {
    // The gateway re-runs this executable as its Linux sandbox helper; that
    // must happen before anything else starts threads.
    match a206_sandbox::dispatch() {
        None => {}
        Some(Ok(code)) => return code,
        Some(Err(error)) => {
            eprintln!("Agent 206 sandbox: {:#}", anyhow::Error::new(error));
            return std::process::ExitCode::FAILURE;
        }
    }
    if let Some(result) = a206_runtime::imports::dispatch() {
        return match result {
            Ok(code) => code,
            Err(error) => {
                eprintln!("Agent 206 import reader: {error:#}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if let Err(error) = native::run() {
        fail(&error);
    }
    std::process::ExitCode::SUCCESS
}

/// Say why the command failed, and end with an error.
#[cfg(not(target_arch = "wasm32"))]
fn fail(error: &anyhow::Error) -> ! {
    eprintln!("Agent 206: {error:#}");
    std::process::exit(1)
}
