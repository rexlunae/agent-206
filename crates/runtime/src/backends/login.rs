//! Signing an ACP agent in to its vendor, in the user's own terminal.
//!
//! The vendor's own sign-in program runs as the user, outside any sandbox,
//! exactly as if they ran it themselves, but with its home pointed at the
//! agent's private profile, where the sandboxed agent later finds it. The
//! flow, its browser page or device code, and the tokens it saves are the
//! vendor's; Agent 206 starts the program and waits, and never reads what
//! it writes.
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

/// The command that signs `backend`'s agent in, for the caller to run with
/// the terminal attached. Its profile is created, private to the user.
pub fn login_command(state_root: &Path, backend: &BackendConfig) -> Result<std::process::Command> {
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
    let program = match &agent.login_program {
        Some(name) => {
            let program =
                std::fs::canonicalize(bin.join(name)).map_err(missing("agent sign-in program"))?;
            check(
                program.is_file() && program.starts_with(&root),
                BackendError::Placement("the sign-in program must be inside the installation"),
            )?;
            program
        }
        None => executable.clone(),
    };
    let profile = acp_profile(state_root, &agent.id);
    let home = profile.join("home");
    std::fs::create_dir_all(&home).map_err(BackendError::Setup)?;
    super::isolation::private(&profile)?;
    let mut command = std::process::Command::new(program);
    command.args(&agent.login_args);
    for (name, value) in home_env(&home) {
        command.env(name, value);
    }
    // The installation's programs first, then the user's own, as in their
    // terminal: a sign-in may open their browser.
    let mut path = std::ffi::OsString::from(bin);
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    command.env("PATH", path);
    Ok(command)
}
