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
//! browser page on a loopback port receives the answer. When this process
//! runs in a terminal, the sign-in gets a pseudo-terminal of its own as its
//! controlling terminal, relayed to the user's, so prompts that open
//! `/dev/tty` (hidden input, for one) work inside the sandbox.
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
    // Named from the data directory as given, as runs name it, so a data
    // directory that is a symbolic link signs in where runs look.
    let profile = acp_profile(state_root, &agent.id);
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
    let prompt = prompt::Prompt::open()?;
    let mut command = sandboxed(
        &program,
        &root,
        &scratch_root,
        &home,
        &state,
        prompt.as_ref().map(|prompt| prompt.path()),
    )?;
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
        .kill_on_drop(true);
    match &prompt {
        Some(prompt) => prompt.attach(&mut command)?,
        None => {
            command
                .stdin(std::process::Stdio::inherit())
                .stdout(std::process::Stdio::inherit())
                .stderr(std::process::Stdio::inherit());
        }
    }
    #[cfg(target_os = "linux")]
    let control = crate::sandbox::Control::bind(&scratch_root.join("control"), None)?;
    let mut child = command.spawn().map_err(BackendError::Spawn)?;
    // The sign-in holds its terminal now; copies kept here would keep its
    // output from ever ending.
    drop(command);
    let relay = prompt.map(prompt::Prompt::relay);
    #[cfg(target_os = "linux")]
    control.ready(&mut child).await?;
    let status = child.wait().await.map_err(BackendError::Io);
    if let Some(relay) = relay {
        relay.finish().await;
    }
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
    terminal: Option<&Path>,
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
        folders: &[],
        execute: false,
        programs: &[],
        hidden: &hidden,
        cwd: home,
        network: a206_sandbox::NetworkAccess::Host,
        // The sign-in talks to the user on the terminal it inherits, or on
        // its own pseudo-terminal relayed to the user's.
        stderr: true,
        terminal,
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
    _terminal: Option<&Path>,
) -> Result<tokio::process::Command> {
    Err(BackendError::Unsupported)
}

/// The sign-in's own terminal, relayed to the user's.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod prompt {
    use super::{BackendError, Result};
    use crate::exec_tool::{
        Size,
        terminal::{Controller, Pair},
    };
    use rustix::termios::{OptionalActions, Termios};
    use std::{
        os::fd::OwnedFd,
        path::{Path, PathBuf},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    use tokio::io::AsyncWriteExt;
    use zeroize::Zeroize;

    /// A pseudo-terminal for the sign-in while the user's terminal is in
    /// raw mode; the user's settings come back when this is dropped.
    pub(super) struct Prompt {
        controller: Controller,
        /// The sign-in's side, until it has started with its own copies.
        device: Option<OwnedFd>,
        path: PathBuf,
        saved: Termios,
        /// The user's suspend character, when one is set.
        suspend: Option<u8>,
    }

    /// The copying between the two terminals while the sign-in runs.
    pub(super) struct Relay {
        prompt: Prompt,
        stop: Arc<AtomicBool>,
        reader: std::thread::JoinHandle<()>,
        input: tokio::task::JoinHandle<()>,
        output: tokio::task::JoinHandle<()>,
    }

    impl Prompt {
        /// A terminal for the sign-in when this process's input and output
        /// are a terminal; `None` keeps ordinary inherited streams.
        pub(super) fn open() -> Result<Option<Self>> {
            let (stdin, stdout) = (std::io::stdin(), std::io::stdout());
            if !rustix::termios::isatty(&stdin) || !rustix::termios::isatty(&stdout) {
                return Ok(None);
            }
            let size = rustix::termios::tcgetwinsize(&stdout)
                .ok()
                .filter(|size| size.ws_col > 0 && size.ws_row > 0)
                .map(|size| Size {
                    columns: size.ws_col,
                    rows: size.ws_row,
                })
                .unwrap_or_default();
            let pair = Pair::open(size)
                .map_err(|error| BackendError::Terminal(std::io::Error::other(error)))?;
            let terminal = |errno: rustix::io::Errno| BackendError::Terminal(errno.into());
            let saved = rustix::termios::tcgetattr(&stdin).map_err(terminal)?;
            let suspend = saved.special_codes[rustix::termios::SpecialCodeIndex::VSUSP];
            // `_POSIX_VDISABLE`: 0 on Linux, 0xff on macOS.
            let suspend = (suspend != 0 && suspend != 0xff).then_some(suspend);
            let mut raw = saved.clone();
            raw.make_raw();
            rustix::termios::tcsetattr(&stdin, OptionalActions::Now, &raw).map_err(terminal)?;
            Ok(Some(Self {
                controller: pair.controller,
                device: Some(pair.device),
                path: pair.path,
                saved,
                suspend,
            }))
        }

        pub(super) fn path(&self) -> &Path {
            &self.path
        }

        /// Make the terminal the sign-in's input, output and errors.
        pub(super) fn attach(&self, command: &mut tokio::process::Command) -> Result<()> {
            let device = || {
                self.device
                    .as_ref()
                    .ok_or_else(|| BackendError::Terminal(std::io::ErrorKind::NotFound.into()))?
                    .try_clone()
                    .map_err(BackendError::Terminal)
            };
            command.stdin(device()?).stdout(device()?).stderr(device()?);
            Ok(())
        }

        /// Copy keystrokes to the sign-in and its output to the user until
        /// [`Relay::finish`].
        pub(super) fn relay(mut self) -> Relay {
            // The output ends only once no copy of the device is left here.
            self.device = None;
            let stop = Arc::new(AtomicBool::new(false));
            let (keys, mut typed) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
            // Standard input has no asynchronous form that leaves the
            // user's terminal untouched, so a thread polls it and stops
            // when asked rather than waiting for one more keystroke.
            // A suspend key would stop only the sandboxed sign-in, which the
            // shell cannot resume, leaving this process waiting on it: the
            // user's suspend character is not passed on. Interrupt still is.
            let suspend = self.suspend;
            let reader = std::thread::spawn({
                let stop = stop.clone();
                move || {
                    let stdin = std::io::stdin();
                    let mut buffer = [0u8; 1024];
                    let wait = rustix::event::Timespec {
                        tv_sec: 0,
                        tv_nsec: 100_000_000,
                    };
                    while !stop.load(Ordering::Relaxed) {
                        let mut ready = [rustix::event::PollFd::new(
                            &stdin,
                            rustix::event::PollFlags::IN,
                        )];
                        match rustix::event::poll(&mut ready, Some(&wait)) {
                            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                            Ok(_) => {}
                            Err(_) => break,
                        }
                        match rustix::io::read(&stdin, &mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(read) => {
                                let typed: Vec<u8> = buffer[..read]
                                    .iter()
                                    .copied()
                                    .filter(|key| Some(*key) != suspend)
                                    .collect();
                                // Keystrokes may be a secret the vendor asked
                                // for; no copy outlives its delivery.
                                buffer.zeroize();
                                if keys.blocking_send(typed).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            });
            let input = tokio::spawn({
                let mut controller = self.controller.clone();
                async move {
                    while let Some(mut keys) = typed.recv().await {
                        let written = controller.write_all(&keys).await;
                        keys.zeroize();
                        if written.is_err() {
                            break;
                        }
                    }
                }
            });
            let output = tokio::spawn({
                let mut controller = self.controller.clone();
                async move {
                    let mut stdout = tokio::io::stdout();
                    // The user's terminal going away ends the relay; the
                    // sign-in's own status reports the outcome.
                    if let Err(error) = tokio::io::copy(&mut controller, &mut stdout).await {
                        tracing::debug!(%error, "sign-in output relay ended");
                    }
                    if let Err(error) = stdout.flush().await {
                        tracing::debug!(%error, "sign-in output not flushed");
                    }
                }
            });
            Relay {
                prompt: self,
                stop,
                reader,
                input,
                output,
            }
        }
    }

    impl Relay {
        /// Once the sign-in has exited: show the rest of its output, stop
        /// reading keystrokes and give the user's terminal back.
        pub(super) async fn finish(self) {
            let Self {
                prompt,
                stop,
                reader,
                input,
                mut output,
            } = self;
            // The output ends when the sign-in's last copy of its terminal
            // closes; a process it left behind must not hold the user here.
            if tokio::time::timeout(Duration::from_secs(2), &mut output)
                .await
                .is_err()
            {
                output.abort();
            }
            stop.store(true, Ordering::Relaxed);
            input.abort();
            if !matches!(
                tokio::task::spawn_blocking(move || reader.join()).await,
                Ok(Ok(()))
            ) {
                tracing::debug!("sign-in keystroke reader did not stop cleanly");
            }
            drop(prompt);
        }
    }

    impl Drop for Prompt {
        fn drop(&mut self) {
            if let Err(error) =
                rustix::termios::tcsetattr(std::io::stdin(), OptionalActions::Now, &self.saved)
            {
                tracing::warn!(%error, "could not restore the terminal's settings");
            }
        }
    }
}

/// No sandboxed sign-in, and so no terminal for it, elsewhere.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod prompt {
    use super::Result;
    use std::path::Path;

    pub(super) enum Prompt {}
    pub(super) enum Relay {}

    impl Prompt {
        pub(super) fn open() -> Result<Option<Self>> {
            Ok(None)
        }
        pub(super) fn path(&self) -> &Path {
            match *self {}
        }
        pub(super) fn attach(&self, _command: &mut tokio::process::Command) -> Result<()> {
            match *self {}
        }
        pub(super) fn relay(mut self) -> Relay {
            // The output ends only once no copy of the device is left here.
            self.device = None;
            match self {}
        }
    }
    impl Relay {
        pub(super) async fn finish(self) {
            match self {}
        }
    }
}
