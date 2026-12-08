//! Signing an ACP agent in to its vendor, in the user's own terminal.
//!
//! The vendor's own sign-in program runs with its home pointed at the
//! agent's private profile, where the sandboxed agent later finds it. The
//! flow, its browser page or device code, and the tokens it saves are the
//! vendor's; Agent 206 starts the program and waits, and never reads what
//! it writes.
//!
//! The agent can write its profile during its runs, so the sign-in runs in
//! the same OS sandbox as the agent, never with the user's own authority:
//! settings or hooks the agent left there reach no more than the agent
//! could. It shares the host's network, so a sign-in that waits for its
//! browser page on a loopback port receives the answer, and it keeps the
//! user's terminal for its prompts.
use super::{BackendError, Result, acp_profile, check, validate_config};
use a206_core::*;
use std::path::{Path, PathBuf};

/// The variables that point a vendor program's settings and sign-in at
/// `home`; the sandboxed runtime gets the same ones.
pub(super) fn home_env(home: &Path) -> [(&'static str, PathBuf); 7] {
    [
        ("HOME", home.to_path_buf()),
        ("CODEX_HOME", home.join(".codex")),
        ("CLAUDE_CONFIG_DIR", home.join(".claude")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_DATA_HOME", home.join(".local/share")),
        ("XDG_CACHE_HOME", home.join(".cache")),
        ("XDG_STATE_HOME", home.join(".local/state")),
    ]
}

/// Run `backend`'s sign-in with this process's terminal and wait for it.
/// Its profile is created, private to the user. The returned status is the
/// sign-in program's own.
pub async fn login(state_root: &Path, backend: &BackendConfig) -> Result<std::process::ExitStatus> {
    validate_config(backend)?;
    let agent = backend.agent.as_ref().ok_or(BackendError::WrongBackend)?;
    let missing = |what| move |source| BackendError::Missing { what, source };
    let root = std::fs::canonicalize(&backend.runtime_root)
        .map_err(missing("backend installation directory"))?;
    let executable =
        std::fs::canonicalize(&backend.executable).map_err(missing("backend executable"))?;
    check(
        executable.is_file() && executable.starts_with(&root),
        BackendError::Placement("executable must be a file inside its installation directory"),
    )?;
    let bin = executable.parent().ok_or(BackendError::Placement(
        "executable must be a file inside its installation directory",
    ))?;
    // The sign-in program, and the entry script the executable runs when
    // the agent has one and signs in through itself.
    let (program, script) = match &agent.login_program {
        Some(name) => (
            std::fs::canonicalize(bin.join(name)).map_err(missing("agent sign-in program"))?,
            None,
        ),
        None => (
            executable.clone(),
            backend
                .adapter_script
                .as_ref()
                .map(std::fs::canonicalize)
                .transpose()
                .map_err(missing("agent entry script"))?,
        ),
    };
    for path in std::iter::once(&program).chain(script.iter()) {
        check(
            path.is_file() && path.starts_with(&root),
            BackendError::Placement("the sign-in program must be inside the installation"),
        )?;
    }
    let state = std::fs::canonicalize(state_root).map_err(missing("application state"))?;
    let profile = acp_profile(&state, &agent.id);
    std::fs::create_dir_all(profile.join("home")).map_err(BackendError::Setup)?;
    super::isolation::private(&profile)?;
    let home = std::fs::canonicalize(profile.join("home")).map_err(BackendError::Setup)?;
    check(
        !home.starts_with(&root) && !root.starts_with(&home),
        BackendError::Placement("an agent's profile must be separate from its installation"),
    )?;
    let scratch = tempfile::Builder::new()
        .prefix("a206-login-")
        .tempdir()
        .map_err(BackendError::Setup)?;
    super::isolation::private(scratch.path())?;
    let scratch_root = std::fs::canonicalize(scratch.path()).map_err(BackendError::Setup)?;
    let tmp = scratch_root.join("tmp");
    std::fs::create_dir(&tmp).map_err(BackendError::Setup)?;
    let mut command = sandboxed(&program, &root, &scratch_root, &home, &state)?;
    command.args(script.iter()).args(&agent.login_args);
    command.env_clear().current_dir(&home).envs(home_env(&home));
    let mut path = std::ffi::OsString::from(bin);
    path.push(":/usr/bin:/bin");
    command
        .env("PATH", path)
        .env("TMPDIR", &tmp)
        .env("LANG", "en_US.UTF-8")
        .env(
            "TERM",
            std::env::var_os("TERM").unwrap_or_else(|| "xterm".into()),
        )
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(target_os = "linux")]
    let control = crate::sandbox::Control::bind(&scratch_root.join("control"), None)?;
    let mut child = command.spawn().map_err(BackendError::Spawn)?;
    #[cfg(target_os = "linux")]
    control.ready(&mut child).await?;
    let status = child.wait().await.map_err(BackendError::Io);
    #[cfg(target_os = "linux")]
    control.stop().await;
    status
}

/// The sandbox the sign-in runs in: the installation to read and run, its
/// profile's home to write, the host's network, nothing else of the user's.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sandboxed(
    program: &Path,
    root: &Path,
    scratch: &Path,
    home: &Path,
    state: &Path,
) -> Result<tokio::process::Command> {
    let helper = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(BackendError::Helper)?;
    let mut hidden = a206_sandbox::hidden_home_paths();
    hidden.push(state.to_path_buf());
    let profile = a206_sandbox::Profile {
        helper: &helper,
        executable: program,
        root,
        scratch,
        home: Some(home),
        control: &scratch.join("control"),
        workspace: None,
        execute: false,
        programs: &[],
        hidden: &hidden,
        cwd: home,
        network: a206_sandbox::NetworkAccess::Host,
        // The sign-in talks to the user on the terminal it inherits.
        stderr: true,
        terminal: None,
    };
    Ok(tokio::process::Command::from(profile.command()?))
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn sandboxed(
    _program: &Path,
    _root: &Path,
    _scratch: &Path,
    _home: &Path,
    _state: &Path,
) -> Result<tokio::process::Command> {
    Err(BackendError::Unsupported)
}
