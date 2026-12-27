//! Fail closed outside supported OS isolation. Clearing environment is not a sandbox.
//! `a206_sandbox` confines the runtime: bubblewrap namespaces with Landlock
//! inside on Linux, a Seatbelt profile on macOS. Other platforms refuse.
use super::{BackendError, MissingPath, Result, check};
use a206_core::*;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::{Child, Command};

fn reject_program_workspace_overlap(programs: &[PathBuf], workspace: &Path) -> Result<()> {
    check(
        !programs
            .iter()
            .any(|program| program.starts_with(workspace) || workspace.starts_with(program)),
        BackendError::Placement("program directories must not overlap a writable workspace"),
    )
}

/// How a runtime reaches its model.
#[derive(Clone, Copy)]
pub enum Access<'a> {
    /// Only through the run's credential proxy on this loopback port,
    /// presenting `token`, a revocable proxy capability.
    Proxy { port: u16, token: &'a str },
    /// Under the vendor sign-in the agent keeps in `profile`, a directory
    /// only this agent's sandbox mounts, through the tunnel proxy on this
    /// loopback port, which reaches only the agent's vendor hosts.
    OwnSignIn { profile: &'a Path, port: u16 },
}

pub struct Process {
    pub child: Child,
    pub cwd: PathBuf,
    pub workspace: Option<PathBuf>,
    _scratch: tempfile::TempDir,
    #[cfg(unix)]
    group: Option<nix::unistd::Pid>,
    #[cfg(target_os = "linux")]
    control: Option<crate::sandbox::Control>,
}
impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            if let Some(group) = self.group.take() {
                // Cleanup: the group may already have exited, and there is no caller to report to.
                nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL).ignore();
            }
        }
    }
}
impl Process {
    pub async fn launch(
        config: &BackendConfig,
        thread: &Thread,
        workspace: Option<&Path>,
        state_root: &Path,
        programs: &[PathBuf],
        access: Access<'_>,
    ) -> Result<Self> {
        // An agent under its own sign-in keeps its home in its profile,
        // mounted beside the run's own short-lived scratch directory, which
        // holds the control sockets and so must keep a short path.
        let profile = match access {
            Access::OwnSignIn { profile, .. } => {
                std::fs::create_dir_all(profile.join("home")).map_err(BackendError::Setup)?;
                private(profile)?;
                Some(std::fs::canonicalize(profile).map_err(BackendError::Setup)?)
            }
            Access::Proxy { .. } => None,
        };
        let scratch = tempfile::Builder::new()
            .prefix("a206-backend-")
            .tempdir()
            .map_err(BackendError::Setup)?;
        private(scratch.path())?;
        let scratch_root = std::fs::canonicalize(scratch.path()).map_err(BackendError::Setup)?;
        let profile_home = profile.as_ref().map(|profile| profile.join("home"));
        let missing = |what: MissingPath, path: &Path| {
            let path = path.to_path_buf();
            move |source| BackendError::Missing { what, path, source }
        };
        let root = std::fs::canonicalize(&config.runtime_root).map_err(missing(
            MissingPath::InstallDir,
            Path::new(&config.runtime_root),
        ))?;
        let executable = std::fs::canonicalize(&config.executable).map_err(missing(
            MissingPath::Executable,
            Path::new(&config.executable),
        ))?;
        check(
            executable.is_file() && executable.starts_with(&root),
            BackendError::Placement("executable must be a file inside its installation directory"),
        )?;
        let state_root = std::fs::canonicalize(state_root)
            .map_err(missing(MissingPath::ApplicationState, state_root))?;
        if let Some(profile) = &profile {
            check(
                !profile.starts_with(&state_root)
                    && !state_root.starts_with(profile)
                    && !profile.starts_with(&root)
                    && !root.starts_with(profile),
                BackendError::Placement(
                    "an agent's profile must be separate from its installation and application state",
                ),
            )?;
        }
        check(
            !state_root.starts_with(&root) && !root.starts_with(&state_root),
            BackendError::Placement(
                "backend installation must be separate from private application state",
            ),
        )?;
        if let Some(home) = std::env::var_os("HOME") {
            check(
                !Path::new(&home).starts_with(&root),
                BackendError::Placement(
                    "backend installation directory must not expose the user's home directory",
                ),
            )?;
        }
        let script = config
            .adapter_script
            .as_ref()
            .map(|script_path| {
                std::fs::canonicalize(script_path)
                    .map_err(missing(MissingPath::AdapterScript, Path::new(script_path)))
            })
            .transpose()?;
        if let Some(script) = &script {
            check(
                script.is_file() && script.starts_with(&root),
                BackendError::Placement("adapter script must be inside its installation directory"),
            )?;
        }
        let project = workspace
            .map(|project_path| {
                std::fs::canonicalize(project_path)
                    .map_err(missing(MissingPath::ProjectDir, project_path))
            })
            .transpose()?;
        if let Some(project) = &project {
            check(
                !project.starts_with(&root) && !root.starts_with(project),
                BackendError::Placement(
                    "backend installation and project directories must not overlap",
                ),
            )?;
        }
        let workspace = if thread
            .grant
            .capabilities
            .contains(&Capability::ReadWorkspace)
        {
            let path = project.ok_or(BackendError::Placement(
                "project access requires an associated project",
            ))?;
            check(
                path.is_dir() && !path.starts_with(&state_root),
                BackendError::Placement("invalid backend workspace"),
            )?;
            Some(path)
        } else {
            None
        };
        #[cfg(unix)]
        let mut hidden = a206_sandbox::hidden_home_paths();
        #[cfg(not(unix))]
        let mut hidden = Vec::new();
        hidden.push(state_root.clone());
        // Checked again as the runtime starts: a directory may have changed
        // since it was saved. Without Execute nothing in them could run.
        let programs = if thread.grant.capabilities.contains(&Capability::Execute) {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let programs = crate::exec_tool::programs::validate(
                programs,
                &[],
                &hidden,
                home.as_deref(),
                &state_root,
            )?;
            if thread
                .grant
                .capabilities
                .contains(&Capability::WriteWorkspace)
                && let Some(workspace) = workspace.as_deref()
            {
                reject_program_workspace_overlap(&programs, workspace)?;
            }
            programs
        } else {
            vec![]
        };
        // Start outside the user's project so engines cannot discover ambient project
        // settings, hooks, plugins or MCP servers during their own initialization.
        let cwd = scratch_root.join("workspace");
        std::fs::create_dir(&cwd).map_err(BackendError::Setup)?;
        let home = match &profile_home {
            Some(home) => home.clone(),
            None => {
                let home = scratch_root.join("home");
                std::fs::create_dir(&home).map_err(BackendError::Setup)?;
                home
            }
        };
        let tmp = scratch_root.join("tmp");
        std::fs::create_dir(&tmp).map_err(BackendError::Setup)?;
        #[cfg(target_os = "linux")]
        let control = crate::sandbox::Control::bind(
            &scratch_root.join("control"),
            Some(match access {
                Access::Proxy { port, .. } | Access::OwnSignIn { port, .. } => port,
            }),
        )?;
        if let Some(profile) = &profile
            && let Some(workspace) = &workspace
        {
            check(
                !workspace.starts_with(profile) && !profile.starts_with(workspace),
                BackendError::Placement("an agent's profile must not overlap the project"),
            )?;
        }
        let mounts = Mounts {
            root: &root,
            scratch: &scratch_root,
            home: profile_home.as_deref(),
            workspace: workspace.as_deref().unwrap_or(&cwd),
            hidden: &hidden,
            programs: &programs,
        };
        let mut command = sandbox_command(&executable, &mounts, thread, access)?;
        let bin = executable.parent().ok_or(BackendError::Placement(
            "executable must be a file inside its installation directory",
        ))?;
        // `validate` refused program directories containing a separator.
        let mut path = std::ffi::OsString::from(bin);
        #[cfg(unix)]
        {
            for directory in a206_sandbox::program_search_path(&programs) {
                path.push(":");
                path.push(directory);
            }
        }

        path.push(":/usr/bin:/bin");
        command
            .env_clear()
            .current_dir(&cwd)
            .envs(super::login::home_env(&home))
            .env("TMPDIR", &tmp)
            .env("PATH", path)
            .env("LANG", "en_US.UTF-8")
            .env("NO_BROWSER", "1")
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        match (config.kind, access) {
            (CodingBackend::Codex, Access::Proxy { port, token }) => {
                std::fs::create_dir(home.join(".codex")).map_err(BackendError::Setup)?;
                let base_url = format!("http://127.0.0.1:{port}/v1");
                let settings = toml::toml! {
                    model_provider = "agent206"
                    [model_providers.agent206]
                    name = "Agent 206 scoped proxy"
                    base_url = (base_url)
                    wire_api = "responses"
                    env_key = "A206_PROXY_TOKEN"
                    requires_openai_auth = false
                    [features]
                    multi_agent = false
                    apps = false
                    web_search = false
                };
                let settings = toml::to_string(&settings).map_err(BackendError::Configuration)?;
                std::fs::write(home.join(".codex/config.toml"), settings)
                    .map_err(BackendError::Setup)?;
                command.args(["app-server"]).env("A206_PROXY_TOKEN", token);
            }
            (CodingBackend::ClaudeAgent, Access::Proxy { port, token }) => {
                command
                    .arg(script.ok_or(BackendError::Adapter)?)
                    .env("ANTHROPIC_BASE_URL", format!("http://127.0.0.1:{port}"))
                    // This is a revocable proxy capability, never the upstream API key.
                    .env("ANTHROPIC_API_KEY", token)
                    .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
            }
            (CodingBackend::Acp, Access::OwnSignIn { port, .. }) => {
                let agent = config.agent.as_ref().ok_or(BackendError::WrongBackend)?;
                let proxy = format!("http://127.0.0.1:{port}");
                // Checked above to lie inside the installation.
                command.args(script.iter()).args(&agent.args);
                // Every common HTTP stack reads one of these; Node's own
                // fetch reads them only when told to.
                for name in [
                    "HTTPS_PROXY",
                    "https_proxy",
                    "HTTP_PROXY",
                    "http_proxy",
                    "ALL_PROXY",
                    "all_proxy",
                ] {
                    command.env(name, &proxy);
                }
                // Internal agent-to-language-server loopback RPCs must not be
                // sent to the HTTPS CONNECT tunnel proxy; Linux `--unshare-net`
                // and macOS Seatbelt already confine loopback inside the sandbox.
                for name in ["NO_PROXY", "no_proxy"] {
                    command.env(name, "127.0.0.1,localhost,::1");
                }
                command
                    .env("NODE_USE_ENV_PROXY", "1")
                    .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
            }
            (CodingBackend::Native, _) => return Err(BackendError::Native),
            _ => return Err(BackendError::WrongBackend),
        }
        #[cfg(unix)]
        command.process_group(0);
        // Bubblewrap and the helper report setup failures here before the
        // runtime starts; the runtime's own stderr stays discarded.
        #[cfg(target_os = "linux")]
        command.stderr(Stdio::piped());
        let child = command.spawn().map_err(BackendError::Spawn)?;
        #[cfg(unix)]
        let group = Some(nix::unistd::Pid::from_raw(
            child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .ok_or(BackendError::ProcessId)?,
        ));
        // Only the Linux readiness check below needs `mut`.
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut process = Self {
            child,
            cwd,
            workspace,
            _scratch: scratch,
            #[cfg(unix)]
            group,
            #[cfg(target_os = "linux")]
            control: Some(control),
        };
        // Dropping `process` on failure tears the sandbox down.
        #[cfg(target_os = "linux")]
        if let Some(control) = &process.control {
            control.ready(&mut process.child).await?;
        }
        Ok(process)
    }
    pub async fn stop(&mut self) {
        #[cfg(unix)]
        {
            if let Some(group) = self.group.take() {
                // Cleanup: the group may already have exited, and there is no caller to report to.
                nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL).ignore();
            }
        }
        // Best-effort teardown of a process that may already have exited.
        self.child.kill().await.ignore();
        self.child.wait().await.ignore();
        #[cfg(target_os = "linux")]
        if let Some(control) = self.control.take() {
            control.stop().await;
        }
    }
}
/// Make a directory private to the user who runs the gateway.
pub(super) fn private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(BackendError::Setup)?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The paths a runtime's sandbox is built from.
// Unread where the platform refuses to sandbox a runtime.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
struct Mounts<'a> {
    /// The runtime's installation, read-only.
    root: &'a Path,
    /// This run's own directory: control socket and starting directory.
    scratch: &'a Path,
    /// An agent's persistent home, mounted writable beside `scratch`.
    home: Option<&'a Path>,
    /// The project, when the thread may read it.
    workspace: &'a Path,
    hidden: &'a [PathBuf],
    /// Checked program directories, read-only and executable.
    programs: &'a [PathBuf],
}
/// `a206_sandbox`: bubblewrap and Landlock on Linux, Seatbelt on macOS.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sandbox_command(
    executable: &Path,
    mounts: &Mounts<'_>,
    thread: &Thread,
    access: Access<'_>,
) -> Result<Command> {
    let Mounts {
        root,
        scratch,
        home,
        workspace: cwd,
        hidden,
        programs,
    } = *mounts;
    let helper = a206_sandbox::helper_executable()?;
    let capabilities = &thread.grant.capabilities;
    let control = scratch.join("control");
    let start = scratch.join("workspace");
    let profile = a206_sandbox::Profile {
        helper: &helper,
        executable,
        root,
        scratch,
        home,
        control: &control,
        workspace: capabilities
            .contains(&Capability::ReadWorkspace)
            .then(|| (cwd, capabilities.contains(&Capability::WriteWorkspace))),
        folders: &[],
        execute: capabilities.contains(&Capability::Execute),
        programs,
        hidden,
        cwd: &start,
        network: match access {
            Access::Proxy { port, .. } => a206_sandbox::NetworkAccess::Proxy(port),
            // The agent makes its own TLS connections through the tunnel.
            Access::OwnSignIn { port, .. } => a206_sandbox::NetworkAccess::Tunnel(port),
        },
        stderr: false,
        terminal: None,
    };
    Ok(Command::from(profile.command()?))
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sandbox_command(
    _executable: &Path,
    _mounts: &Mounts<'_>,
    _thread: &Thread,
    _access: Access<'_>,
) -> Result<Command> {
    Err(BackendError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_directories_cannot_overlap_a_writable_workspace() {
        let workspace = Path::new("/project");
        assert!(
            reject_program_workspace_overlap(&[PathBuf::from("/project/toolchain")], workspace)
                .is_err()
        );
        assert!(reject_program_workspace_overlap(&[PathBuf::from("/")], workspace).is_err());
        assert!(
            reject_program_workspace_overlap(&[PathBuf::from("/opt/toolchain")], workspace).is_ok()
        );
    }
}
