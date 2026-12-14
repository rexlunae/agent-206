//! A sealed environment's own window (ENV-030 – ENV-033).
//!
//! Each environment opens in a process of its own (ENV-001, ENV-030),
//! started with `agent206 environments open NAME`. Its band, in the
//! environment's colour with a lock icon, its name and a Lock button, sits
//! above every page (ENV-031). While the environment is locked the window
//! shows only the band and an unlock form, and has never read its content
//! (ENV-033). Once an unlocked window sees its environment lock, it starts
//! a fresh window process in its place and exits, so nothing it read stays
//! in memory.
use crate::error::ErrorNotice;
use a206_broker::{Client, Reply, Request, Role, WireSecret};
use a206_core::{ErrorReport, Ignore};
use fc_dioxus::prelude::*;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

/// The environment this window process shows, set once at start.
static WINDOW: OnceLock<Window> = OnceLock::new();

/// How often the window reads its environment's state from the main broker.
const POLL: Duration = Duration::from_secs(2);
/// The least time between two input reports to the main broker.
const INPUT_EVERY: Duration = Duration::from_secs(5);
/// How long before an inactivity lock the band warns (ENV-023).
pub(crate) const WARN_SECONDS: u32 = 30;

#[derive(Clone, Debug)]
pub(crate) struct Window {
    main_root: PathBuf,
    id: uuid::Uuid,
}

impl Window {
    /// Environment `id` of the profile at `main_root`.
    pub(crate) fn new(main_root: PathBuf, id: uuid::Uuid) -> Self {
        Self { main_root, id }
    }
    /// The main profile's directory, which every CLI command for this
    /// environment names with `--data-dir`.
    pub(crate) fn main_root(&self) -> &std::path::Path {
        &self.main_root
    }
    fn root(&self) -> PathBuf {
        a206_broker::environment_root(&self.main_root, self.id)
    }
}

/// Make this process the window of environment `id` of the profile at
/// `main_root`. Its client attaches to the environment's own gateway and
/// never starts one: only an unlock does, through the main broker.
pub fn configure_environment(main_root: PathBuf, id: uuid::Uuid) {
    let window = Window { main_root, id };
    let root = window.root();
    if WINDOW.set(window).is_err() {
        return;
    }
    if let Ok(mut client) = crate::client::CLIENT.lock() {
        *client = Some(a206_runtime::control::GatewayController::attach(root, None));
    }
    if let Ok(mut target) = crate::client::TARGET.lock() {
        *target = Some((a206_core::GatewayTarget::Local, true));
    }
}

/// The environment this window shows, if it is an environment's window.
pub(crate) fn window() -> Option<&'static Window> {
    WINDOW.get()
}

/// What the band shows: only what the main window may also show (ENV-035).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) name: String,
    pub(crate) icon: String,
    pub(crate) color: String,
    pub(crate) unlocked: bool,
    pub(crate) locks_in: Option<u32>,
}

/// The main vault broker, which keeps this environment's record and key.
/// The window never starts one: it is running whenever an environment is
/// unlocked, and a locked one waits for it.
async fn main_broker(window: &Window) -> Result<Client, ErrorReport> {
    main_broker_at(&window.main_root).await
}

/// The main vault broker of the profile at `main_root`, checked to be new
/// enough for environments. Never started here.
pub(crate) async fn main_broker_at(main_root: &std::path::Path) -> Result<Client, ErrorReport> {
    let client = Client::connect(main_root, Role::User)
        .await
        .map_err(|error| a206_runtime::error::report(&error))?;
    // Version 39 is the first that locks idle environments (ENV-021).
    if client.version() < a206_broker::INACTIVITY_VERSION {
        return Err(ErrorReport::new(
            a206_core::ErrorKind::Unavailable,
            "The running vault broker is too old for environments. Stop it with `agent206 vault stop`, then open this window again.",
        ));
    }
    Ok(client)
}

/// Read this environment's look and lock state from the main broker.
async fn look(window: &Window) -> Result<Look, ErrorReport> {
    let mut client = main_broker(window).await?;
    match client.call(Request::Environments).await {
        Ok(Reply::Environments(all)) => all
            .into_iter()
            .find(|e| e.record.id == window.id)
            .map(|e| Look {
                name: e.record.draft.name,
                icon: e.record.draft.icon,
                color: e.record.draft.color,
                unlocked: e.unlocked,
                locks_in: e.locks_in,
            })
            .ok_or_else(|| {
                ErrorReport::new(
                    a206_core::ErrorKind::NotFound,
                    "This environment no longer exists.",
                )
            }),
        Ok(_) => Err(ErrorReport::new(
            a206_core::ErrorKind::Other,
            "The vault broker answered something unexpected.",
        )),
        Err(error) => Err(a206_runtime::error::report(&error)),
    }
}

/// Tell the main broker the user gave input here (ENV-021).
async fn report_input(window: &Window) {
    if let Ok(mut client) = main_broker(window).await {
        // A failure only means the next poll shows the lock.
        client
            .call(Request::EnvironmentInput { id: window.id })
            .await
            .ignore();
    }
}

/// Lock this environment now (ENV-024).
pub(crate) async fn lock(window: &Window) -> Result<(), ErrorReport> {
    let mut client = main_broker(window).await?;
    client
        .call(Request::LockEnvironment { id: window.id })
        .await
        .map(drop)
        .map_err(|error| a206_runtime::error::report(&error))
}

/// Unlock with the main vault's password, or its authenticator code when
/// it has one (ENV-020), then start the environment's gateway or hand the
/// running one its new pairing.
async fn unlock(window: &Window, password: String, code: String) -> Result<(), ErrorReport> {
    let mut client = main_broker(window).await?;
    step_up(&mut client, password, code).await?;
    unlock_stepped_up(&mut client, window).await
}

fn report(error: &(dyn std::error::Error + 'static)) -> ErrorReport {
    a206_runtime::error::report(error)
}

/// Step up on the main vault with its password, or with its authenticator
/// code when one is typed (ENV-020).
pub(crate) async fn step_up(
    client: &mut Client,
    password: String,
    code: String,
) -> Result<(), ErrorReport> {
    let (password, totp) = if code.trim().is_empty() {
        (Some(WireSecret::new(password)), None)
    } else {
        (None, Some(code.trim().to_owned()))
    };
    client
        .call(Request::StepUp { password, totp })
        .await
        .map(drop)
        .map_err(|e| report(&e))
}

/// Unlock `window`'s environment within a step-up already made on
/// `client`, then start its gateway or hand the running one its pairing.
pub(crate) async fn unlock_stepped_up(
    client: &mut Client,
    window: &Window,
) -> Result<(), ErrorReport> {
    let Reply::EnvironmentPairing { token } = client
        .call(Request::UnlockEnvironment { id: window.id })
        .await
        .map_err(|e| report(&e))?
    else {
        return Err(ErrorReport::new(
            a206_core::ErrorKind::Other,
            "The vault broker answered something unexpected.",
        ));
    };
    let root = window.root();
    if a206_runtime::service::connect(&root, false, false)
        .await
        .is_ok()
    {
        a206_runtime::vault::pair_running_gateway(&root, token.expose())
            .await
            .map_err(|e| report(&e))
    } else {
        a206_runtime::service::start_sealed(&root, token.expose())
            .await
            .map(drop)
            .map_err(|e| report(&e))
    }
}

/// Run broker and gateway I/O on a Tokio runtime of its own: the UI's
/// executor is not necessarily Tokio. The worker thread is detached on
/// purpose; its result, or its loss, comes back through the channel.
pub(crate) async fn off_ui<T: Send + 'static>(
    work: impl std::future::Future<Output = Result<T, ErrorReport>> + Send + 'static,
) -> Result<T, ErrorReport> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let worker = std::thread::Builder::new().spawn(move || {
        let result = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(work),
            Err(error) => Err(report(&error)),
        };
        // The caller stopped waiting: nothing is left to tell.
        sender.send(result).ignore();
    });
    if let Err(error) = worker {
        return Err(report(&error));
    }
    receiver.await.unwrap_or_else(|_| {
        Err(ErrorReport::new(
            a206_core::ErrorKind::Other,
            "The vault broker connection ended without an answer.",
        ))
    })
}

/// Start environment `id`'s window as a process of its own (ENV-001,
/// ENV-030): no process shows two environments, and none shows one beside
/// the main profile. It runs on after the caller ends, and writes nothing
/// to the caller's output (ENV-004).
pub fn open_environment_window(main_root: &std::path::Path, id: uuid::Uuid) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe()?;
    let main_root = main_root.to_path_buf();
    let (sender, receiver) = std::sync::mpsc::channel();
    // The window outlives this call, and often this process, but while this
    // process runs a closed window is its to collect, or it lingers as a
    // zombie. So the thread that launches it stays to wait for it, and is
    // made first: a launched window always has its waiter. Detached on
    // purpose: it ends when the window does, and its status is not needed.
    std::thread::Builder::new()
        .name("environment-window".into())
        .spawn(move || {
            let launched = Command::new(exe)
                .arg("--data-dir")
                .arg(&main_root)
                .arg("environment-window")
                .arg(id.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn();
            match launched {
                Ok(mut child) => {
                    // The caller may have stopped listening; the window
                    // still runs and is still waited for.
                    sender.send(Ok(())).ignore();
                    child.wait().ignore();
                }
                Err(error) => sender.send(Err(error)).ignore(),
            }
        })?;
    receiver.recv().unwrap_or_else(|_| {
        Err(std::io::Error::other(
            "the window launcher ended without saying whether it started",
        ))
    })
}

/// Start a fresh window process for this environment and end this one, so
/// nothing read while it was unlocked stays in memory (ENV-033).
fn reopen_locked() -> ! {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // Ending this process matters more than the new window: if none
    // starts, `environments open` opens it again.
    if let Ok(exe) = std::env::current_exe() {
        std::process::Command::new(exe)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ignore();
    }
    std::process::exit(0)
}

/// The band's tone for an environment colour: the theme's accent set
/// (ENV-032) as the feedback tones the band can paint.
pub(crate) fn tone(color: &str) -> AlertTone {
    match color {
        "green" | "teal" | "emerald" => AlertTone::Success,
        "amber" | "orange" | "yellow" => AlertTone::Warning,
        "red" | "rose" | "pink" => AlertTone::Danger,
        "violet" | "purple" | "indigo" | "blue" | "sky" | "cyan" => AlertTone::Info,
        _ => AlertTone::Neutral,
    }
}

/// The text of the band's countdown, once the lock is near (ENV-023).
pub(crate) fn warning(look: &Look) -> Option<String> {
    let left = look.locks_in.filter(|_| look.unlocked)?;
    (left <= WARN_SECONDS).then(|| {
        format!(
            "{} locks in {left} second{} without input.",
            look.name,
            if left == 1 { "" } else { "s" }
        )
    })
}

/// The band: lock icon, name and a Lock button, in the environment's
/// colour (ENV-031), with the inactivity warning when it is near.
#[component]
pub(crate) fn EnvironmentBand(
    look: Look,
    onlock: EventHandler<()>,
    onstay: EventHandler<()>,
) -> Element {
    let warn = warning(&look);
    let tone = if warn.is_some() {
        AlertTone::Warning
    } else {
        tone(&look.color)
    };
    let name = look.name.clone();
    rsx! {
        Alert { class: "a206-environment-band", banner: true, tone,
            icon: AlertIcon::Custom(rsx! { Icon { name: IconName::Lock, size: IconSize::Sm } }),
            title: rsx! { "{name}" },
            actions: rsx! {
                if warn.is_some() && look.unlocked {
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, onclick: move |_| onstay.call(()), "Stay unlocked" }
                }
                if look.unlocked {
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, onclick: move |_| onlock.call(()),
                        Icon { name: IconName::Lock, size: IconSize::Sm } "Lock" }
                }
            },
            if let Some(warn) = warn { "{warn}" } else if look.unlocked { "Sealed environment" } else { "Locked" }
        }
    }
}

/// Keeps the band current, reports input, and reopens the window when the
/// environment locks. Rendered above every page of an environment window.
#[component]
pub(crate) fn EnvironmentChrome() -> Element {
    let Some(window) = window() else {
        return rsx! {};
    };
    let mut look = use_signal(|| None::<Look>);
    let mut error = use_signal(|| None::<ErrorReport>);
    // Polling: the band's look and the lock (ENV-024).
    use_future(move || async move {
        loop {
            // Fail closed: when the main broker cannot say the environment
            // is unlocked (the main vault locked, the broker gone), the
            // window starts afresh at its unlock form, which shows why.
            match off_ui(self::look(window)).await {
                Ok(current) if current.unlocked => look.set(Some(current)),
                Ok(_) | Err(_) => reopen_locked(),
            }
            futures_timer::Delay::new(POLL).await;
        }
    });
    // User input anywhere in the window restarts the lock period; agent
    // activity and polling never reach this listener (ENV-021). The script
    // is a fixed string written here, with only a number formatted in, and
    // sends back nothing but `true`: no page content or input reaches it.
    // `AppFrame` offers no pointer or wheel handlers, so the listener is
    // installed on the window itself.
    use_future(move || async move {
        let mut listener = document::eval(&format!(
            r#"
            let last = 0;
            const tell = () => {{
                const now = Date.now();
                if (now - last >= {every}) {{ last = now; dioxus.send(true); }}
            }};
            for (const kind of ["keydown", "pointerdown", "wheel", "touchstart"]) {{
                window.addEventListener(kind, tell, {{ capture: true, passive: true }});
            }}
            "#,
            every = INPUT_EVERY.as_millis()
        ));
        while listener.recv::<bool>().await.is_ok() {
            off_ui(async move {
                report_input(window).await;
                Ok(())
            })
            .await
            .ignore();
        }
    });
    let title = look().map(|l| format!("{} — Agent 206", l.name));
    rsx! {
        if let Some(title) = title { document::Title { "{title}" } }
        if let Some(current) = look() {
            EnvironmentBand { look: current,
                onlock: move |_| { spawn(async move { if let Err(report) = off_ui(lock(window)).await { error.set(Some(report)); } }); },
                onstay: move |_| { spawn(async move { off_ui(async move { report_input(window).await; Ok(()) }).await.ignore(); }); },
            }
        }
        if let Some(report) = error() { ErrorNotice { report, title: "Could not lock".to_owned() } }
    }
}

/// A locked environment's whole window (ENV-033): the band and an unlock
/// form. It reads no content; once unlocked it shows `children`.
#[component]
pub(crate) fn EnvironmentGate(children: Element) -> Element {
    let Some(window) = window() else {
        return children;
    };
    let mut look = use_signal(|| None::<Look>);
    let mut opened = use_signal(|| false);
    let mut error = use_signal(|| None::<ErrorReport>);
    let mut busy = use_signal(|| false);
    let mut password = use_signal(String::new);
    let mut code = use_signal(String::new);
    use_future(move || async move {
        loop {
            match off_ui(self::look(window)).await {
                Ok(current) => {
                    if current.unlocked && !opened() {
                        opened.set(true);
                    }
                    look.set(Some(current));
                }
                Err(report) => error.set(Some(report)),
            }
            if opened() {
                return;
            }
            futures_timer::Delay::new(POLL).await;
        }
    });
    if opened() {
        return children;
    }
    let name = look()
        .map(|l| l.name)
        .unwrap_or_else(|| "Environment".to_owned());
    rsx! {
        document::Title { "{name} (locked) — Agent 206" }
        AppFrame { class: "a206-shell",
            AppMain {
                if let Some(current) = look() {
                    EnvironmentBand { look: current, onlock: move |_| {}, onstay: move |_| {} }
                }
                AppView { id: "environment-unlock",
                    Stack {
                        h1 { "Unlock {name}" }
                        p { "Enter your main vault's password, or its authenticator code if it has one. The environment's gateway starts once it opens." }
                        Field { label: rsx! { "Main vault password" },
                            Input { r#type: InputType::Password, autocomplete: "current-password", value: ReadSignal::from(password), oninput: move |v| password.set(v) }
                        }
                        Field { label: rsx! { "Authenticator code" }, hint: rsx! { "Only if your vault has two-factor authentication." },
                            Input { autocomplete: "one-time-code", inputmode: "numeric", value: ReadSignal::from(code), oninput: move |v| code.set(v) }
                        }
                        if let Some(report) = error() { ErrorNotice { report, title: "Could not unlock".to_owned() } }
                        Cluster {
                            Button { variant: ButtonVariant::Primary, busy: busy(),
                                onclick: move |_| {
                                    let (typed, typed_code) = (password.peek().clone(), code.peek().clone());
                                    password.set(String::new());
                                    code.set(String::new());
                                    busy.set(true);
                                    spawn(async move {
                                        match off_ui(unlock(window, typed, typed_code)).await {
                                            Ok(()) => { error.set(None); opened.set(true); }
                                            Err(report) => error.set(Some(report)),
                                        }
                                        busy.set(false);
                                    });
                                },
                                Icon { name: IconName::Lock, size: IconSize::Sm } "Unlock"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(unlocked: bool, locks_in: Option<u32>) -> Look {
        Look {
            name: "Research".into(),
            icon: "lock".into(),
            color: "violet".into(),
            unlocked,
            locks_in,
        }
    }

    /// ENV-023: the band warns only in the last 30 seconds before an
    /// inactivity lock, and never for a locked environment.
    #[test]
    fn the_band_warns_only_near_the_lock() {
        assert_eq!(warning(&look(true, Some(600))), None);
        assert_eq!(warning(&look(true, None)), None);
        assert_eq!(
            warning(&look(true, Some(30))).as_deref(),
            Some("Research locks in 30 seconds without input.")
        );
        assert_eq!(
            warning(&look(true, Some(1))).as_deref(),
            Some("Research locks in 1 second without input.")
        );
        assert_eq!(warning(&look(false, Some(1))), None);
    }

    /// ENV-031: every colour paints a band; unknown ones fall back to neutral.
    #[test]
    fn colours_map_to_band_tones() {
        assert_eq!(tone("violet"), AlertTone::Info);
        assert_eq!(tone("green"), AlertTone::Success);
        assert_eq!(tone("red"), AlertTone::Danger);
        assert_eq!(tone("amber"), AlertTone::Warning);
        assert_eq!(tone("mauve"), AlertTone::Neutral);
    }

    /// ENV-031: the band names the environment, shows a Lock button while
    /// unlocked, and adds Stay unlocked only near the lock.
    #[test]
    fn the_band_shows_name_lock_and_warning() {
        let render = |look: Look| {
            let mut dom = VirtualDom::new_with_props(
                |props: BandProps| rsx! { EnvironmentBand { look: props.look, onlock: |_| {}, onstay: |_| {} } },
                BandProps { look },
            );
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        };
        let calm = render(look(true, Some(600)));
        assert!(calm.contains("Research") && calm.contains("Lock"), "{calm}");
        assert!(!calm.contains("Stay unlocked"), "{calm}");
        let near = render(look(true, Some(12)));
        assert!(
            near.contains("Stay unlocked") && near.contains("12 seconds"),
            "{near}"
        );
        let locked = render(look(false, None));
        assert!(
            locked.contains("Locked") && !locked.contains("Stay unlocked"),
            "{locked}"
        );
    }

    #[derive(Clone, PartialEq, Props)]
    struct BandProps {
        look: Look,
    }
}
