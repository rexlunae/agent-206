//! Sealed environments as the user's own windows and command line see them:
//! what the main vault says of each, what can be asked of it, and the window
//! an environment opens in. An environment's content is read by its own
//! window alone (ENV-030, ENV-035).
use crate::vault::VaultError;
pub use a206_vault::{
    DEFAULT_LOCK_MINUTES, EnvironmentDraft, EnvironmentRecord, EnvironmentState,
    MAX_ENVIRONMENT_NAME, MAX_LOCK_MINUTES, MIN_LOCK_MINUTES, same_name,
};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

/// How often a window reads the environments from the main vault.
pub const POLL: Duration = Duration::from_secs(2);
/// The least time between two reports of the user's input (ENV-021).
pub const INPUT_EVERY: Duration = Duration::from_secs(5);
/// How long before an inactivity lock its window warns (ENV-023).
const WARN_SECONDS: u32 = 30;
/// How long an environment's window may take to be there before whoever opened
/// it stops waiting to hear.
#[cfg(unix)]
const OPENS_WITHIN: Duration = Duration::from_secs(10);

/// Icons offered for an environment: names from the app's icon set
/// (ENV-032), with their labels.
pub const ICONS: [(&str, &str); 6] = [
    ("lock", "Lock"),
    ("eye-off", "Hidden"),
    ("star", "Star"),
    ("folder", "Folder"),
    ("globe", "Globe"),
    ("code", "Code"),
];

/// Colours offered for an environment: the accents a band can be painted in
/// (ENV-031, ENV-032), with their labels.
pub const COLORS: [(&str, &str); 5] = [
    ("blue", "Blue"),
    ("green", "Green"),
    ("amber", "Amber"),
    ("red", "Red"),
    ("slate", "Grey"),
];

/// Where environment `id` of the profile at `main_root` keeps its state.
pub fn root(main_root: &Path, id: Uuid) -> PathBuf {
    a206_broker::environment_root(main_root, id)
}

/// Something the user asks the main vault about its environments. All but
/// listing, changing, locking and input take a step-up.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    List,
    Create(EnvironmentDraft),
    Change(Uuid, EnvironmentDraft),
    Delete(Uuid),
    /// Open its vault, and have its gateway run with it (ENV-020).
    Unlock(Uuid),
    Lock(Uuid),
    LockAll,
    /// The user typed, clicked or scrolled in its window (ENV-021).
    Input(Uuid),
}

/// What the main vault answers to an [`Ask`].
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Listed(Vec<EnvironmentState>),
    /// It created or changed this one.
    Kept(EnvironmentRecord),
    Done,
}

/// Unlock environment `id` of the profile at `main_root` within the step-up
/// `client` made on the main vault. Its gateway starts, or takes the new
/// pairing if it runs already: without it the gateway would lose its vault.
///
/// A broker too old to lock an idle environment (ENV-021) is not asked to
/// unlock one: it would stay open past its lock period.
#[cfg(unix)]
pub async fn unlock(
    client: &mut a206_broker::Client,
    main_root: &Path,
    id: Uuid,
) -> Result<(), VaultError> {
    use a206_broker::{INACTIVITY_VERSION, Reply, Request};
    if client.version() < INACTIVITY_VERSION {
        return Err(VaultError::FeatureUnsupported {
            required: INACTIVITY_VERSION,
            offered: client.version(),
        });
    }
    let Reply::EnvironmentPairing { token } =
        client.call(Request::UnlockEnvironment { id }).await?
    else {
        return Err(VaultError::UnexpectedReply);
    };
    let root = root(main_root, id);
    if crate::vault::gateway_running(&root).await {
        return crate::vault::pair_running_gateway(&root, token.expose()).await;
    }
    crate::service::start_sealed(&root, token.expose())
        .await
        .map(drop)
        .map_err(VaultError::Gateway)
}

/// How an environment stands, for a list of them.
pub fn state_words(environment: &EnvironmentState) -> String {
    match (environment.unlocked, environment.locks_in) {
        (false, _) => "Locked".to_owned(),
        (true, None) => "Unlocked".to_owned(),
        (true, Some(seconds)) => format!("Unlocked, locks in {}", clock(seconds)),
    }
}

/// `seconds` as minutes and seconds.
pub fn clock(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// What an environment's window says once its lock is near (ENV-023).
pub fn warning(environment: &EnvironmentState) -> Option<String> {
    let left = environment.locks_in.filter(|_| environment.unlocked)?;
    (left <= WARN_SECONDS).then(|| {
        let s = if left == 1 { "" } else { "s" };
        let name = &environment.record.draft.name;
        format!("{name} locks in {left} second{s} without input.")
    })
}

/// The minutes of a lock period the user wrote, or what is wrong with them.
pub fn lock_minutes(written: &str) -> Result<u16, String> {
    let minutes = written.trim().parse().ok();
    minutes
        .filter(|minutes| (MIN_LOCK_MINUTES..=MAX_LOCK_MINUTES).contains(minutes))
        .ok_or_else(|| {
            format!(
                "Enter a whole number of minutes from {MIN_LOCK_MINUTES} to {MAX_LOCK_MINUTES}."
            )
        })
}

/// The app that draws an environment's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renderer {
    Dioxus,
    Gpui,
}

/// Why an environment's window did not open. It writes nothing (ENV-004), so
/// that it ended is all there is to know.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("the environment's window could not be started")]
    Start(#[from] std::io::Error),
    #[error("the environment's window ended before it was shown")]
    Ended,
}

/// Start environment `id`'s window as a process of its own (ENV-001,
/// ENV-030): no process shows two environments, and none shows one beside
/// the main profile. It runs on after the caller ends, and writes nothing
/// to the caller's output (ENV-004). A window that gpui draws tells others of
/// itself once it is there, so its opening is waited for.
#[cfg(unix)]
pub async fn open_window(main_root: &Path, id: Uuid, renderer: Renderer) -> Result<(), OpenError> {
    use a206_core::Ignore as _;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut window = Command::new(std::env::current_exe()?);
    window
        .arg("--data-dir")
        .arg(main_root)
        .arg("environment-window")
        .arg(id.to_string())
        .args((renderer == Renderer::Gpui).then_some("--gpui"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let main_root = main_root.to_owned();
    // The window outlives this call, and often this process, but while this
    // process runs a closed window is its to collect, or it lingers as a
    // zombie. So the thread that launches it stays to wait for it, and is
    // made first: a launched window always has its waiter. Detached on
    // purpose: it ends when the window does, and its status is not needed.
    std::thread::Builder::new()
        .name("environment-window".into())
        .spawn(move || match window.spawn() {
            Ok(mut child) => {
                let opened = match renderer {
                    Renderer::Dioxus => Ok(()),
                    Renderer::Gpui => shown(&mut child, || Claim::is_taken(&main_root, id)),
                };
                // The caller may have stopped listening; the window still
                // runs and is still waited for.
                sender.send(opened).ignore();
                child.wait().ignore();
            }
            Err(error) => sender.send(Err(error.into())).ignore(),
        })?;
    receiver.await.unwrap_or_else(|_| {
        let words = "the window launcher ended without saying whether it started";
        Err(std::io::Error::other(words).into())
    })
}

#[cfg(not(unix))]
pub async fn open_window(_: &Path, _: Uuid, _: Renderer) -> Result<(), OpenError> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into())
}

/// Wait until `child` shows its window, as `is_there` tells, or ends. One
/// that ends well found another window of its environment.
#[cfg(unix)]
fn shown(child: &mut std::process::Child, is_there: impl Fn() -> bool) -> Result<(), OpenError> {
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return status.success().then_some(()).ok_or(OpenError::Ended);
        }
        // A slow one may still come.
        if is_there() || started.elapsed() > OPENS_WITHIN {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The socket the window of environment `id` listens on. It is in the private
/// directory of the main profile's vault, which every environment's record is
/// in, since the environment's own directory is made only as it is first
/// unlocked.
#[cfg(unix)]
fn window_socket(main_root: &Path, id: Uuid) -> PathBuf {
    let mut name = std::ffi::OsString::from("window-");
    name.extend(root(main_root, id).file_name());
    name.push(".sock");
    a206_broker::vault_path(main_root).with_file_name(name)
}

/// The claim of this process to be the one window of its environment
/// (ENV-035): opening the environment again brings that window to the front.
#[cfg(unix)]
#[derive(Debug)]
pub struct Claim {
    socket: PathBuf,
}

#[cfg(unix)]
impl Claim {
    /// Be the window of environment `id` of the profile at `main_root`, and
    /// have `raise` run each time it is opened again. `None` when another
    /// window is: that one was brought to the front.
    pub fn new(
        main_root: &Path,
        id: Uuid,
        raise: impl Fn() + Send + 'static,
    ) -> std::io::Result<Option<Self>> {
        use a206_core::Ignore as _;
        use std::os::unix::net::{UnixListener, UnixStream};
        let socket = window_socket(main_root, id);
        if UnixStream::connect(&socket).is_ok() {
            return Ok(None);
        }
        // What a window that did not end by itself left behind; binding says
        // what is wrong with anything else in the way.
        std::fs::remove_file(&socket).ignore();
        let listener = UnixListener::bind(&socket)?;
        // Ends with the process. An opening says nothing: that it came is all
        // there is to know.
        std::thread::Builder::new()
            .name("environment-raise".into())
            .spawn(move || {
                for opened in listener.incoming() {
                    if opened.is_err() {
                        return;
                    }
                    raise();
                }
            })?;
        Ok(Some(Self { socket }))
    }

    /// Whether another window has environment `id`, which was then brought to
    /// the front.
    pub fn is_taken(main_root: &Path, id: Uuid) -> bool {
        use std::os::unix::net::UnixStream;
        UnixStream::connect(window_socket(main_root, id)).is_ok()
    }
}

#[cfg(unix)]
impl Drop for Claim {
    /// The next window of the environment is on its own.
    fn drop(&mut self) {
        use a206_core::Ignore as _;
        std::fs::remove_file(&self.socket).ignore();
    }
}

/// Tells the process of an environment's window that a lock started it, not
/// the user: it waits to be asked before it asks for anything (ENV-033).
const AFTER_LOCK: &str = "--after-lock";

/// Start this window's process again and end this one, so that nothing read
/// while its environment was unlocked stays in memory (ENV-033).
pub fn reopen() -> ! {
    use a206_core::Ignore as _;
    use std::process::{Command, Stdio};
    // Ending this process matters more than the new window: if none starts,
    // the user opens it again.
    if let Ok(exe) = std::env::current_exe() {
        Command::new(exe)
            .args(std::env::args_os().skip(1).filter(|arg| arg != AFTER_LOCK))
            .arg(AFTER_LOCK)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ignore();
    }
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(unlocked: bool, locks_in: Option<u32>) -> EnvironmentState {
        EnvironmentState {
            record: EnvironmentRecord {
                id: Uuid::new_v4(),
                draft: EnvironmentDraft::new("Research", ICONS[0].0, COLORS[0].0),
                created: 0,
            },
            unlocked,
            locks_in,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_window_that_ends_before_it_is_shown_did_not_open() {
        use std::process::Command;
        let run = |script: &str| Command::new("sh").args(["-c", script]).spawn().unwrap();
        let ended = shown(&mut run("exit 1"), || false);
        assert!(matches!(ended, Err(OpenError::Ended)), "{ended:?}");
        // It found another window of its environment.
        shown(&mut run("exit 0"), || false).unwrap();
        // It is there, and stays.
        let mut window = run("exec sleep 60");
        shown(&mut window, || true).unwrap();
        assert!(window.try_wait().unwrap().is_none());
        window.kill().unwrap();
        window.wait().unwrap();
    }

    /// ENV-035: a second window of an environment finds the first, which
    /// hears of it, until that one ends.
    #[cfg(unix)]
    #[test]
    fn an_environment_has_one_window() {
        let main = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let claim = |raise: Box<dyn Fn() + Send>| Claim::new(main.path(), id, raise);
        let nothing = || Box::new(|| {}) as Box<dyn Fn() + Send>;
        // It was never unlocked: only the main vault is there.
        let vault = a206_broker::vault_path(main.path());
        std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
        // A window that crashed left its socket.
        let left = window_socket(main.path(), id);
        drop(std::os::unix::net::UnixListener::bind(left).unwrap());
        assert!(!Claim::is_taken(main.path(), id));
        let (sender, raised) = std::sync::mpsc::channel();
        let first = claim(Box::new(move || sender.send(()).unwrap())).unwrap();
        assert!(first.is_some());
        assert!(claim(nothing()).unwrap().is_none());
        raised.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(Claim::is_taken(main.path(), id));
        assert!(!Claim::is_taken(main.path(), Uuid::new_v4()));
        assert!(!root(main.path(), id).exists());
        drop(first);
        assert!(!Claim::is_taken(main.path(), id));
        assert!(claim(nothing()).unwrap().is_some());
    }

    /// ENV-023: it warns only in the last 30 seconds before an inactivity
    /// lock, and never while it is locked.
    #[test]
    fn a_window_warns_only_near_the_lock() {
        let warns = |unlocked, left| warning(&environment(unlocked, left));
        assert_eq!(warns(true, Some(600)), None);
        assert_eq!(warns(true, None), None);
        assert_eq!(
            warns(true, Some(30)).as_deref(),
            Some("Research locks in 30 seconds without input.")
        );
        assert_eq!(
            warns(true, Some(1)).as_deref(),
            Some("Research locks in 1 second without input.")
        );
        assert_eq!(warns(false, Some(1)), None);
    }

    #[test]
    fn a_list_says_how_long_until_the_lock() {
        let words = |unlocked, left| state_words(&environment(unlocked, left));
        assert_eq!(words(false, None), "Locked");
        assert_eq!(words(true, None), "Unlocked");
        assert_eq!(words(true, Some(65)), "Unlocked, locks in 1:05");
    }

    #[test]
    fn a_lock_period_is_whole_minutes_in_range() {
        assert_eq!(lock_minutes(" 10 "), Ok(10));
        for refused in ["", "0", "241", "1.5", "-1", "ten"] {
            assert!(lock_minutes(refused).is_err(), "{refused}");
        }
    }

    /// ENV-032: what is offered is accepted by the vault.
    #[test]
    fn every_look_offered_can_be_kept() {
        for (icon, _) in ICONS {
            for (color, _) in COLORS {
                assert_eq!(EnvironmentDraft::new("One", icon, color).check(), Ok(()));
            }
        }
    }
}
