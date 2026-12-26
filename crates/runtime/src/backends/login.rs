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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Maximum UTF-8 bytes retained in a gateway-managed login session's output.
const MAX_LOGIN_OUTPUT_BYTES: usize = 16 * 1024;
/// Maximum unique `https://` sign-in URLs tracked per login session.
const MAX_LOGIN_URLS: usize = 8;
/// Maximum bytes accepted in one `SendBackendLoginInput` call.
const MAX_LOGIN_INPUT_BYTES: usize = 4 * 1024;
/// Minimum trimmed reply length tracked for echo redaction (keeps short
/// menu/confirmation replies like `y`, `n`, `1` from corrupting prose/URLs).
const MIN_REDACTED_REPLY_LEN: usize = 4;
/// Maximum distinct submitted replies retained for echo redaction.
const MAX_REDACTED_REPLIES: usize = 64;
/// Hard timeout for a gateway-managed login session.
const LOGIN_SESSION_TIMEOUT: Duration = Duration::from_secs(600);
/// PTY width for gateway-managed login sessions (wide enough to avoid wrapping
/// most OAuth authorization URLs).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const SESSION_PTY_COLUMNS: u16 = 240;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const SESSION_PTY_ROWS: u16 = 24;

/// Validated paths and temporary scratch directory shared by CLI and
/// gateway-managed vendor sign-ins.
struct PreparedLogin {
    agent_id: String,
    root: PathBuf,
    program: PathBuf,
    script: Option<PathBuf>,
    bin: PathBuf,
    home: PathBuf,
    state: PathBuf,
    scratch: tempfile::TempDir,
    scratch_root: PathBuf,
    tmp: PathBuf,
    login_args: Vec<String>,
}

fn prepare_login(state_root: &Path, backend: &BackendConfig) -> Result<PreparedLogin> {
    validate_config(backend)?;
    let agent = backend.agent.as_ref().ok_or(BackendError::WrongBackend)?;
    let missing = |what: super::MissingPath, path: &Path| {
        let path = path.to_path_buf();
        move |source| BackendError::Missing { what, path, source }
    };
    let root = std::fs::canonicalize(&backend.runtime_root).map_err(missing(
        super::MissingPath::InstallDir,
        Path::new(&backend.runtime_root),
    ))?;
    let executable = std::fs::canonicalize(&backend.executable).map_err(missing(
        super::MissingPath::Executable,
        Path::new(&backend.executable),
    ))?;
    check(
        executable.is_file() && executable.starts_with(&root),
        BackendError::Placement("executable must be a file inside its installation directory"),
    )?;
    let bin = executable
        .parent()
        .ok_or(BackendError::Placement(
            "executable must be a file inside its installation directory",
        ))?
        .to_path_buf();
    // The sign-in program, and the entry script the executable runs when
    // the agent has one and signs in through itself.
    let (program, script) = match &agent.login_program {
        Some(name) => {
            let login_path = bin.join(name);
            (
                std::fs::canonicalize(&login_path)
                    .map_err(missing(super::MissingPath::LoginProgram, &login_path))?,
                None,
            )
        }
        None => (
            executable.clone(),
            backend
                .adapter_script
                .as_ref()
                .map(|script_path| {
                    std::fs::canonicalize(script_path).map_err(missing(
                        super::MissingPath::LoginEntryScript,
                        Path::new(script_path),
                    ))
                })
                .transpose()?,
        ),
    };
    for path in std::iter::once(&program).chain(script.iter()) {
        check(
            path.is_file() && path.starts_with(&root),
            BackendError::Placement("the sign-in program must be inside the installation"),
        )?;
    }
    let state = std::fs::canonicalize(state_root)
        .map_err(missing(super::MissingPath::ApplicationState, state_root))?;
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
    Ok(PreparedLogin {
        agent_id: agent.id.clone(),
        root,
        program,
        script,
        bin,
        home,
        state,
        scratch,
        scratch_root,
        tmp,
        login_args: agent.login_args.clone(),
    })
}

fn build_command(
    prepared: &PreparedLogin,
    terminal: Option<&Path>,
) -> Result<tokio::process::Command> {
    let mut command = sandboxed(
        &prepared.program,
        &prepared.root,
        &prepared.scratch_root,
        &prepared.home,
        &prepared.state,
        terminal,
    )?;
    command
        .args(prepared.script.iter())
        .args(&prepared.login_args);
    command
        .env_clear()
        .current_dir(&prepared.home)
        .envs(home_env(&prepared.home));
    let mut path = std::ffi::OsString::from(&prepared.bin);
    path.push(":/usr/bin:/bin");
    command
        .env("PATH", path)
        .env("TMPDIR", &prepared.tmp)
        .env("LANG", "en_US.UTF-8")
        .env(
            "TERM",
            std::env::var_os("TERM").unwrap_or_else(|| "xterm".into()),
        )
        .kill_on_drop(true);
    Ok(command)
}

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
    let prepared = prepare_login(state_root, backend)?;
    let prompt = prompt::Prompt::open()?;
    let mut command = build_command(&prepared, prompt.as_ref().map(|prompt| prompt.path()))?;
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
    let control = crate::sandbox::Control::bind(&prepared.scratch_root.join("control"), None)?;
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
    drop(prepared.scratch);
    status
}

/// A gateway-managed, sandboxed vendor sign-in running on a pseudo-terminal.
pub struct LoginSession {
    id: Id,
    agent: String,
    inner: Arc<Mutex<SessionInner>>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    writer: tokio::sync::Mutex<crate::exec_tool::terminal::Controller>,
    cancel: tokio_util::sync::CancellationToken,
    done: Arc<tokio::sync::Notify>,
}

struct SessionInner {
    phase: BackendLoginPhase,
    processor: OutputProcessor,
    /// Non-trivial replies sent through `send_input`, kept zeroized in memory
    /// so PTY echo never reveals masked verification codes or tokens in output.
    submitted_replies: Vec<Zeroizing<String>>,
    exit_code: Option<i32>,
    error: Option<ErrorReport>,
    finished_at: Option<Instant>,
}

impl LoginSession {
    pub fn id(&self) -> Id {
        self.id
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    pub fn is_running(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.phase == BackendLoginPhase::Running)
            .unwrap_or(false)
    }

    pub fn finished_at(&self) -> Option<Instant> {
        self.inner.lock().ok().and_then(|inner| inner.finished_at)
    }

    pub fn state(&self) -> BackendLoginState {
        let Ok(inner) = self.inner.lock() else {
            return BackendLoginState {
                session: self.id,
                agent: self.agent.clone(),
                phase: BackendLoginPhase::Failed,
                output: String::new(),
                urls: Vec::new(),
                exit_code: None,
                error: Some(ErrorReport::new(
                    ErrorKind::Internal,
                    "sign-in session state lock poisoned",
                )),
                existing: false,
            };
        };
        let output = inner.processor.redacted_output(&inner.submitted_replies);
        BackendLoginState {
            session: self.id,
            agent: self.agent.clone(),
            phase: inner.phase,
            output,
            urls: inner.processor.urls.clone(),
            exit_code: inner.exit_code,
            error: inner.error.clone(),
            existing: false,
        }
    }

    /// Write interactive text (such as a verification code or newline) to the
    /// sign-in PTY. `input` is zeroized on drop and never logged.
    pub async fn send_input(&self, input: LoginInput) -> Result<()> {
        if input.len() > MAX_LOGIN_INPUT_BYTES {
            return Err(BackendError::LoginInputTooLarge);
        }
        if !self.is_running() {
            return Err(BackendError::LoginEnded);
        }
        if let Ok(mut inner) = self.inner.lock() {
            for line in input.as_str().split(['\r', '\n']) {
                let trimmed = line.trim();
                if trimmed.len() >= MIN_REDACTED_REPLY_LEN
                    && !inner
                        .submitted_replies
                        .iter()
                        .any(|seen| seen.as_str() == trimmed)
                {
                    if inner.submitted_replies.len() >= MAX_REDACTED_REPLIES {
                        inner.submitted_replies.remove(0);
                    }
                    inner
                        .submitted_replies
                        .push(Zeroizing::new(trimmed.to_owned()));
                }
            }
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use tokio::io::AsyncWriteExt;
            let mut writer = self.writer.lock().await;
            writer
                .write_all(input.as_str().as_bytes())
                .await
                .map_err(BackendError::Io)?;
            writer.flush().await.map_err(BackendError::Io)?;
            drop(input);
            Ok(())
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            drop(input);
            Err(BackendError::Unsupported)
        }
    }

    /// Request cancellation without waiting.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Request cancellation and wait briefly for the child process to stop so
    /// the returned state reflects `Cancelled`.
    pub async fn cancel_and_wait(&self) {
        self.cancel.cancel();
        if !self.is_running() {
            return;
        }
        let notified = self.done.notified();
        if !self.is_running() {
            return;
        }
        if tokio::time::timeout(Duration::from_secs(3), notified)
            .await
            .is_err()
        {
            tracing::debug!(session = %self.id, "timed out waiting for cancelled login session");
        }
    }
}

/// Launch `backend`'s vendor sign-in program inside the OS sandbox on a PTY
/// managed by the gateway. `activity_guard` is held until the child process
/// exits and cleanup finishes so graceful gateway drain waits for it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub async fn start_session<G: Send + 'static>(
    state_root: &Path,
    backend: &BackendConfig,
    activity_guard: G,
) -> Result<Arc<LoginSession>> {
    use crate::exec_tool::{Size, terminal::Pair};
    use tokio::io::AsyncReadExt;

    let prepared = prepare_login(state_root, backend)?;
    let pair = Pair::open(Size {
        columns: SESSION_PTY_COLUMNS,
        rows: SESSION_PTY_ROWS,
    })
    .map_err(|error| BackendError::Terminal(std::io::Error::other(error)))?;
    let mut command = build_command(&prepared, Some(&pair.path))?;
    let clone_device = || pair.device.try_clone().map_err(BackendError::Terminal);
    command
        .stdin(clone_device()?)
        .stdout(clone_device()?)
        .stderr(clone_device()?);
    #[cfg(target_os = "linux")]
    let control = crate::sandbox::Control::bind(&prepared.scratch_root.join("control"), None)?;
    let mut child = command.spawn().map_err(BackendError::Spawn)?;
    // Drop the device descriptors held by this process so the PTY controller
    // observes EOF as soon as the sandboxed sign-in process exits.
    drop(command);
    drop(pair.device);
    #[cfg(target_os = "linux")]
    control.ready(&mut child).await?;

    let session_id = Id::new_v4();
    let inner = Arc::new(Mutex::new(SessionInner {
        phase: BackendLoginPhase::Running,
        processor: OutputProcessor::default(),
        submitted_replies: Vec::new(),
        exit_code: None,
        error: None,
        finished_at: None,
    }));
    let cancel = tokio_util::sync::CancellationToken::new();
    let done = Arc::new(tokio::sync::Notify::new());
    let mut reader_controller = pair.controller.clone();
    let writer = tokio::sync::Mutex::new(pair.controller);

    let reader_inner = inner.clone();
    let reader_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        let mut partial_pending = false;
        loop {
            let next = if partial_pending {
                match tokio::time::timeout(
                    Duration::from_millis(150),
                    reader_controller.read(&mut buf),
                )
                .await
                {
                    Ok(res) => res,
                    Err(_) => {
                        if let Ok(mut guard) = reader_inner.lock() {
                            guard.processor.scan_current_line_urls(true);
                        }
                        partial_pending = false;
                        continue;
                    }
                }
            } else {
                reader_controller.read(&mut buf).await
            };
            match next {
                Ok(0) => break,
                Ok(n) => {
                    if let Ok(mut guard) = reader_inner.lock() {
                        guard.processor.push_bytes(&buf[..n]);
                        partial_pending = !guard.processor.text.ends_with('\n');
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "backend login PTY read ended");
                    break;
                }
            }
        }
    });

    let wait_inner = inner.clone();
    let wait_cancel = cancel.clone();
    let wait_done = done.clone();
    let scratch = prepared.scratch;
    // Detached monitor owns the sandboxed child, scratch directory, Linux
    // control channel, and gateway background-work guard until cleanup finishes.
    tokio::spawn(async move {
        let _activity_guard = activity_guard;
        let outcome = tokio::select! {
            status = child.wait() => Outcome::Exited(status),
            () = wait_cancel.cancelled() => {
                if let Err(error) = child.kill().await {
                    tracing::debug!(%error, "backend login process already exited before kill");
                }
                if let Err(error) = child.wait().await {
                    tracing::debug!(%error, "backend login wait after cancel kill failed");
                }
                Outcome::Cancelled
            }
            () = tokio::time::sleep(LOGIN_SESSION_TIMEOUT) => {
                if let Err(error) = child.kill().await {
                    tracing::debug!(%error, "backend login process already exited before timeout kill");
                }
                if let Err(error) = child.wait().await {
                    tracing::debug!(%error, "backend login wait after timeout kill failed");
                }
                Outcome::TimedOut
            }
        };
        // Give the PTY reader a brief moment to flush any final output lines.
        let mut reader_task = reader_task;
        if tokio::time::timeout(Duration::from_millis(500), &mut reader_task)
            .await
            .is_err()
        {
            reader_task.abort();
        }
        #[cfg(target_os = "linux")]
        control.stop().await;
        drop(scratch);

        if let Ok(mut guard) = wait_inner.lock() {
            guard.processor.flush_pending();
            match outcome {
                Outcome::Exited(Ok(status)) => {
                    guard.exit_code = status.code();
                    if wait_cancel.is_cancelled() {
                        guard.phase = BackendLoginPhase::Cancelled;
                    } else if status.success() {
                        guard.phase = BackendLoginPhase::Succeeded;
                    } else {
                        guard.phase = BackendLoginPhase::Failed;
                        let detail = match status.code() {
                            Some(code) => format!("sign-in exited with status {code}"),
                            None => "sign-in ended by signal".to_owned(),
                        };
                        guard.error = Some(ErrorReport::new(ErrorKind::Unavailable, detail));
                    }
                }
                Outcome::Exited(Err(error)) => {
                    guard.phase = BackendLoginPhase::Failed;
                    guard.error = Some(ErrorReport::new(
                        ErrorKind::Internal,
                        format!("could not wait for sign-in process: {error}"),
                    ));
                }
                Outcome::Cancelled => {
                    guard.phase = BackendLoginPhase::Cancelled;
                }
                Outcome::TimedOut => {
                    guard.phase = BackendLoginPhase::Failed;
                    guard.error = Some(ErrorReport::new(
                        ErrorKind::Timeout,
                        "agent sign-in timed out after 10 minutes",
                    ));
                }
            }
            guard.finished_at = Some(Instant::now());
        }
        wait_done.notify_waiters();
    });

    Ok(Arc::new(LoginSession {
        id: session_id,
        agent: prepared.agent_id,
        inner,
        writer,
        cancel,
        done,
    }))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
enum Outcome {
    Exited(std::io::Result<std::process::ExitStatus>),
    Cancelled,
    TimedOut,
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub async fn start_session<G: Send + 'static>(
    _state_root: &Path,
    _backend: &BackendConfig,
    _activity_guard: G,
) -> Result<Arc<LoginSession>> {
    Err(BackendError::Unsupported)
}

/// Incremental ANSI-stripping, bounded-buffer, URL-extracting PTY output parser.
#[derive(Default)]
struct OutputProcessor {
    /// Clean text lines retained up to [`MAX_LOGIN_OUTPUT_BYTES`].
    text: String,
    /// Trailing incomplete UTF-8 bytes carried between PTY reads.
    utf8_carry: Vec<u8>,
    /// Current ANSI escape parser state.
    esc: EscState,
    /// Pending carriage return waiting to see if `\n` follows.
    pending_cr: bool,
    /// Deduplicated `https://` sign-in URLs discovered in order of appearance.
    urls: Vec<String>,
}

#[derive(Default)]
enum EscState {
    #[default]
    Ground,
    Escape,
    Csi,
    Osc(String),
    OscEsc(String),
    Charset,
}

impl OutputProcessor {
    fn push_bytes(&mut self, bytes: &[u8]) {
        self.utf8_carry.extend_from_slice(bytes);
        loop {
            match std::str::from_utf8(&self.utf8_carry) {
                Ok(valid) => {
                    let owned = valid.to_owned();
                    self.utf8_carry.clear();
                    self.push_str(&owned);
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        let valid =
                            String::from_utf8_lossy(&self.utf8_carry[..valid_up_to]).into_owned();
                        self.push_str(&valid);
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            self.utf8_carry.drain(..valid_up_to + invalid_len);
                            self.push_str("\u{FFFD}");
                        }
                        None => {
                            self.utf8_carry.drain(..valid_up_to);
                            break;
                        }
                    }
                }
            }
        }
        self.scan_current_line_urls(false);
    }

    fn flush_pending(&mut self) {
        if !self.utf8_carry.is_empty() {
            let tail = String::from_utf8_lossy(&self.utf8_carry).into_owned();
            self.utf8_carry.clear();
            self.push_str(&tail);
        }
        self.pending_cr = false;
        self.scan_current_line_urls(true);
    }

    fn push_str(&mut self, chunk: &str) {
        for ch in chunk.chars() {
            match std::mem::take(&mut self.esc) {
                EscState::Ground => {
                    if ch == '\x1b' {
                        self.esc = EscState::Escape;
                        continue;
                    }
                    if self.pending_cr {
                        self.pending_cr = false;
                        if ch == '\n' {
                            self.scan_current_line_urls(true);
                            self.text.push('\n');
                            self.enforce_limit();
                            continue;
                        }
                        // Bare CR rewrites the current line (e.g. spinners);
                        // scan for URLs before discarding the overwritten line.
                        self.scan_current_line_urls(true);
                        let line_start = self.text.rfind('\n').map_or(0, |i| i + 1);
                        self.text.truncate(line_start);
                    }
                    match ch {
                        '\r' => self.pending_cr = true,
                        '\n' => {
                            self.scan_current_line_urls(true);
                            self.text.push('\n');
                            self.enforce_limit();
                        }
                        '\t' => {
                            self.text.push('\t');
                            self.enforce_limit();
                        }
                        '\x08' => {
                            if !self.text.ends_with('\n') {
                                self.text.pop();
                            }
                        }
                        c if c.is_control() => {}
                        c => {
                            self.text.push(c);
                            self.enforce_limit();
                        }
                    }
                }
                EscState::Escape => match ch {
                    '[' => self.esc = EscState::Csi,
                    ']' => self.esc = EscState::Osc(String::new()),
                    '(' | ')' | '*' | '+' => self.esc = EscState::Charset,
                    _ => self.esc = EscState::Ground,
                },
                EscState::Charset => {
                    self.esc = EscState::Ground;
                }
                EscState::Csi => {
                    if ('@'..='~').contains(&ch) {
                        self.esc = EscState::Ground;
                    } else {
                        self.esc = EscState::Csi;
                    }
                }
                EscState::Osc(mut buf) => match ch {
                    '\x07' => {
                        self.record_osc_urls(&buf);
                        self.esc = EscState::Ground;
                    }
                    '\x1b' => self.esc = EscState::OscEsc(buf),
                    c => {
                        if buf.len() < 2048 {
                            buf.push(c);
                        }
                        self.esc = EscState::Osc(buf);
                    }
                },
                EscState::OscEsc(buf) => {
                    if ch == '\\' {
                        self.record_osc_urls(&buf);
                        self.esc = EscState::Ground;
                    } else {
                        self.esc = EscState::Ground;
                    }
                }
            }
        }
    }

    fn record_osc_urls(&mut self, osc: &str) {
        // OSC 8 hyperlinks have the form `8;<params>;<uri>`.
        if let Some(rest) = osc.strip_prefix("8;")
            && let Some((_, uri)) = rest.split_once(';')
        {
            self.extract_urls_from(uri, true);
        }
    }

    fn scan_current_line_urls(&mut self, line_complete: bool) {
        let line_start = self.text.rfind('\n').map_or(0, |i| i + 1);
        let line = self.text[line_start..].to_owned();
        self.extract_urls_from(&line, line_complete);
    }

    fn extract_urls_from(&mut self, text: &str, line_complete: bool) {
        if self.urls.len() >= MAX_LOGIN_URLS {
            return;
        }
        let mut rest = text;
        while let Some(pos) = rest.find("https://") {
            let candidate = &rest[pos..];
            let end = candidate
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`'));
            let (raw, next_rest) = match end {
                Some(idx) => (&candidate[..idx], &candidate[idx..]),
                None if line_complete => (candidate, ""),
                // URL runs to the end of an incomplete PTY chunk; wait for a
                // terminator, newline, or idle flush so we never emit a prefix.
                None => break,
            };
            if let Some(clean) = sanitize_login_url(raw)
                && !self.urls.contains(&clean)
            {
                self.urls.push(clean);
                if self.urls.len() >= MAX_LOGIN_URLS {
                    break;
                }
            }
            rest = next_rest;
        }
    }

    fn enforce_limit(&mut self) {
        if self.text.len() <= MAX_LOGIN_OUTPUT_BYTES {
            return;
        }
        let excess = self.text.len() - MAX_LOGIN_OUTPUT_BYTES;
        let mut cut = excess;
        while cut < self.text.len() && !self.text.is_char_boundary(cut) {
            cut += 1;
        }
        if let Some(nl) = self.text[cut..].find('\n') {
            cut += nl + 1;
        }
        self.text.drain(..cut);
    }

    fn redacted_output(&self, submitted_replies: &[Zeroizing<String>]) -> String {
        let mut text =
            a206_leak_scan::redact(&self.text).map_or_else(|| self.text.clone(), |r| r.text);
        if !submitted_replies.is_empty() {
            let mut replies: Vec<&str> = submitted_replies.iter().map(|s| s.as_str()).collect();
            replies.sort_by_key(|s| std::cmp::Reverse(s.len()));
            for secret in replies {
                if !secret.is_empty() && text.contains(secret) {
                    text = text.replace(secret, "[redacted reply]");
                }
            }
        }
        text
    }
}

/// Validate and trim a candidate `https://` sign-in URL, rejecting non-HTTPS
/// schemes, credentials in URLs, IP literals, and local/private hostnames.
fn sanitize_login_url(raw: &str) -> Option<String> {
    let mut trimmed = raw;
    loop {
        let before = trimmed;
        trimmed =
            trimmed.trim_end_matches(['.', ',', ';', ':', '!', '?', ']', '}', '>', '\'', '"']);
        if trimmed.ends_with(')') {
            let opens = trimmed.bytes().filter(|&b| b == b'(').count();
            let closes = trimmed.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                trimmed = &trimmed[..trimmed.len() - 1];
            }
        }
        if trimmed == before {
            break;
        }
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if a206_leak_scan::redact(trimmed).is_some() {
        return None;
    }
    match parsed.host()? {
        url::Host::Domain(domain) => {
            let lower = domain.to_ascii_lowercase();
            if !lower.contains('.')
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
            {
                return None;
            }
        }
        url::Host::Ipv4(_) | url::Host::Ipv6(_) => return None,
    }
    Some(trimmed.to_owned())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_processor_strips_ansi_handles_split_urls_and_extracts_osc8() {
        let mut proc = OutputProcessor::default();
        // Split a long OAuth URL across two PTY reads: must not record a truncated prefix.
        proc.push_bytes(b"\x1b[32mOpen\x1b[0m https://accounts.example.test/o/oauth2?client=abc");
        assert!(
            proc.urls.is_empty(),
            "incomplete URL at end of chunk must wait for completion"
        );
        proc.push_bytes(b"&redirect=http%3A%2F%2F127.0.0.1%3A9999).\r\n");
        assert_eq!(
            proc.urls,
            vec![
                "https://accounts.example.test/o/oauth2?client=abc&redirect=http%3A%2F%2F127.0.0.1%3A9999"
            ]
        );

        // OSC 8 hyperlink and spinner carriage-return overwrite.
        proc.push_bytes(
            b"\x1b]8;;https://auth.example.test/device(v1)\x07Sign in\x1b]8;;\x07\rDone!\n",
        );
        assert_eq!(proc.urls.len(), 2);
        assert_eq!(proc.urls[1], "https://auth.example.test/device(v1)");
        assert!(
            proc.redacted_output(&[])
                .contains("Open https://accounts.example.test")
        );
        assert!(proc.redacted_output(&[]).contains("Done!"));
        assert!(!proc.redacted_output(&[]).contains("\x1b["));
    }

    #[test]
    fn sanitize_login_url_rejects_non_https_local_and_credentialed_urls() {
        assert_eq!(
            sanitize_login_url("https://accounts.example.test/login?a=1)."),
            Some("https://accounts.example.test/login?a=1".to_owned())
        );
        assert_eq!(
            sanitize_login_url("http://accounts.example.test/login"),
            None
        );
        assert_eq!(sanitize_login_url("https://localhost/login"), None);
        assert_eq!(sanitize_login_url("https://127.0.0.1:8443/login"), None);
        assert_eq!(sanitize_login_url("https://foo.local/login"), None);
        assert_eq!(
            sanitize_login_url("https://user:pass@accounts.example.test/login"),
            None
        );
        assert_eq!(sanitize_login_url("file:///etc/passwd"), None);
    }

    #[test]
    fn output_processor_redacts_api_keys_submitted_replies_and_bounds_buffer() {
        let mut proc = OutputProcessor::default();
        let fake_key = format!("sk-ant-{}", "a".repeat(40));
        let user_code = "987654-custom-code";
        proc.push_bytes(format!("Echoed token: {fake_key}\nCode: {user_code}\n").as_bytes());
        let submitted = vec![Zeroizing::new(user_code.to_owned())];
        let shown = proc.redacted_output(&submitted);
        assert!(!shown.contains(&fake_key));
        assert!(!shown.contains(user_code));
        assert!(shown.contains("[redacted reply]"));

        let line = format!("{}\n", "x".repeat(200));
        for _ in 0..200 {
            proc.push_bytes(line.as_bytes());
        }
        assert!(proc.text.len() <= MAX_LOGIN_OUTPUT_BYTES);
    }
}
