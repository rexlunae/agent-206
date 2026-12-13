//! First-time gateway setup for every client: choose this computer or an SSH
//! gateway, review an unknown host key's fingerprint, and save the choice
//! before anything connects. Desktop and terminal clients run SSH themselves;
//! the web client asks its bridge, which runs SSH and owns known_hosts, so the
//! browser only ever sees fingerprints.
use crate::{PageFrame, State, error::ErrorNotice};
use a206_core::{ErrorReport, GatewayProbe, GatewayTarget, HostKey, SetupStatus};
use fc_dioxus::prelude::*;

pub(crate) use backend::status;

#[cfg(not(target_arch = "wasm32"))]
mod backend {
    use crate::{PROFILE, SETUP_ERROR, TARGET};
    use a206_core::{ErrorKind, ErrorReport, GatewayProbe, GatewayTarget, SetupStatus};
    use a206_runtime::connection::{self, ConnectionError};
    use std::path::PathBuf;

    /// The runtime already traced the failure where it happened; this only
    /// captures it for display.
    fn report(error: &ConnectionError) -> ErrorReport {
        a206_runtime::error::report(error)
    }
    fn profile() -> Result<(PathBuf, Option<String>), ErrorReport> {
        PROFILE
            .lock()
            .ok()
            .and_then(|profile| profile.clone())
            .ok_or_else(|| {
                ErrorReport::new(
                    ErrorKind::Internal,
                    "this client was started without a profile",
                )
            })
    }
    /// Run setup I/O on its own runtime: the UI executor is not necessarily Tokio.
    /// The worker thread is detached deliberately; its result (or its loss) comes
    /// back through the channel, and its processes are killed on drop.
    async fn off_ui<T: Send + 'static>(
        work: impl Future<Output = Result<T, ConnectionError>> + Send + 'static,
    ) -> Result<T, ErrorReport> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|source| ConnectionError::SetupWorker {
                    source: Some(source),
                })
                .and_then(|runtime| runtime.block_on(work));
            // The receiver is gone only if the setup screen was closed; nothing to report.
            let _delivery = sender.send(result);
        });
        match receiver.await {
            Ok(result) => result.map_err(|error| report(&error)),
            Err(_) => Err(report(&ConnectionError::SetupWorker { source: None })),
        }
    }
    pub(crate) async fn status() -> Result<SetupStatus, ErrorReport> {
        // Report the gateway in use, not a file another client may have rewritten.
        let (active, pinned) = TARGET
            .lock()
            .ok()
            .and_then(|target| target.clone())
            .map_or((None, false), |(target, pinned)| (Some(target), pinned));
        let problem = SETUP_ERROR.lock().ok().and_then(|problem| problem.clone());
        Ok(SetupStatus {
            active,
            pinned,
            problem,
        })
    }
    pub(super) async fn probe(endpoint: String) -> Result<GatewayProbe, ErrorReport> {
        let (root, _) = profile()?;
        off_ui(async move { connection::probe(&root, &endpoint).await }).await
    }
    pub(super) async fn trust(
        endpoint: String,
        fingerprint: String,
    ) -> Result<GatewayProbe, ErrorReport> {
        let (root, _) = profile()?;
        off_ui(
            async move { connection::trust_fingerprints(&root, &endpoint, &[fingerprint]).await },
        )
        .await
    }
    pub(super) async fn save(target: GatewayTarget) -> Result<(), ErrorReport> {
        let (root, _) = profile()?;
        let check = (root.clone(), target.clone());
        off_ui(async move { connection::verify(&check.0, &check.1).await }).await?;
        connection::save_target(&root, None, target.clone()).map_err(|error| report(&error))?;
        if let Ok(mut slot) = SETUP_ERROR.lock() {
            *slot = None;
        }
        // The controller owns its own threads, so it is created here on the UI
        // thread rather than on the short-lived setup worker.
        crate::connect(root.clone(), &target, false);
        // Setup saves the profile's default gateway.
        crate::client::set_active_name(
            connection::load(&root)
                .ok()
                .flatten()
                .map(|profile| profile.default_name().to_owned()),
        );
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
mod backend {
    use a206_core::{
        ErrorKind, ErrorReport, GatewayProbe, GatewayTarget, SetupReply, SetupRequest, SetupStatus,
    };

    async fn ask(request: SetupRequest) -> Result<SetupReply, ErrorReport> {
        match crate::web_request("/api/setup", request).await? {
            SetupReply::Error(report) => Err(report),
            reply => Ok(reply),
        }
    }
    fn unexpected(reply: SetupReply) -> ErrorReport {
        ErrorReport::new(
            ErrorKind::Protocol,
            format!("the web bridge answered setup with {reply:?}"),
        )
    }
    pub(crate) async fn status() -> Result<SetupStatus, ErrorReport> {
        match ask(SetupRequest::Status).await? {
            SetupReply::Status(status) => Ok(status),
            reply => Err(unexpected(reply)),
        }
    }
    pub(super) async fn probe(endpoint: String) -> Result<GatewayProbe, ErrorReport> {
        match ask(SetupRequest::Probe { endpoint }).await? {
            SetupReply::Probe(probe) => Ok(probe),
            reply => Err(unexpected(reply)),
        }
    }
    pub(super) async fn trust(
        endpoint: String,
        fingerprint: String,
    ) -> Result<GatewayProbe, ErrorReport> {
        match ask(SetupRequest::Trust {
            endpoint,
            fingerprint,
        })
        .await?
        {
            SetupReply::Probe(probe) => Ok(probe),
            reply => Err(unexpected(reply)),
        }
    }
    pub(super) async fn save(target: GatewayTarget) -> Result<(), ErrorReport> {
        match ask(SetupRequest::Save { target }).await? {
            SetupReply::Saved => Ok(()),
            reply => Err(unexpected(reply)),
        }
    }
}

/// Where the last check, trust or save stands.
#[derive(Clone, PartialEq, Debug)]
enum Check {
    Idle,
    Checking,
    ReviewKeys(Vec<HostKey>),
    Ready(String),
    Failed(ErrorReport),
}
impl Check {
    fn from(result: Result<GatewayProbe, ErrorReport>) -> Self {
        match result {
            Ok(GatewayProbe::Reachable { version }) => Self::Ready(version),
            Ok(GatewayProbe::Unverified { keys }) => Self::ReviewKeys(keys),
            Err(report) => Self::Failed(report),
        }
    }
    /// The part a finished check moves on to, from the part that started it.
    fn next_part(&self, from: Part) -> Part {
        match self {
            Self::ReviewKeys(_) => Part::Host,
            Self::Ready(_) => Part::Connect,
            Self::Idle | Self::Checking | Self::Failed(_) => from,
        }
    }
}

/// The parts of gateway setup, shown one at a time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Place,
    Address,
    Host,
    Connect,
}
impl Part {
    fn title(self) -> &'static str {
        match self {
            Self::Place => "Where it runs",
            Self::Address => "SSH address",
            Self::Host => "Verify the host",
            Self::Connect => "Connect",
        }
    }
    /// The parts a gateway of this kind goes through, in order.
    fn all(ssh: bool) -> &'static [Part] {
        if ssh {
            &[Self::Place, Self::Address, Self::Host, Self::Connect]
        } else {
            &[Self::Place, Self::Connect]
        }
    }
    /// How this part stands while `at` is on screen and `check` is the last result.
    fn state(self, at: Part, check: &Check) -> StepState {
        if self == at && matches!(check, Check::Failed(_)) {
            return StepState::Failed;
        }
        let done = match self {
            Self::Place => at != Self::Place,
            Self::Address => matches!(check, Check::ReviewKeys(_) | Check::Ready(_)),
            Self::Host => matches!(check, Check::Ready(_)),
            // Connecting leaves setup, so it is never shown finished.
            Self::Connect => false,
        };
        if done {
            StepState::Complete
        } else {
            StepState::Upcoming
        }
    }
    /// Whether someone may go back to this part from `at`.
    fn reachable(self, at: Part, check: &Check, ssh: bool) -> bool {
        let parts = Self::all(ssh);
        let index = |part| parts.iter().position(|own| *own == part);
        match (index(self), index(at)) {
            (Some(own), Some(shown)) => {
                own < shown
                    || self.state(at, check) == StepState::Complete
                    // A successful check still holds until the address or kind changes.
                    || (self == Self::Connect && matches!(check, Check::Ready(_)))
            }
            _ => false,
        }
    }
    /// The part Back opens from this one. A host that was already known was
    /// never shown for review, so Back passes over it.
    fn back(self, ssh: bool, reviewed: bool) -> Part {
        let parts = Self::all(ssh);
        let index = parts.iter().position(|part| *part == self).unwrap_or(0);
        parts[..index]
            .iter()
            .rev()
            .copied()
            .find(|part| *part != Self::Host || reviewed)
            .unwrap_or(Self::Place)
    }
}

/// Switch the workspace to the gateway just saved: drop everything the previous
/// gateway reported, and invalidate its in-flight refreshes, before the new one
/// answers (or fails to).
async fn finish(mut state: State, target: GatewayTarget) -> Result<(), ErrorReport> {
    backend::save(target).await?;
    let generation = state.gateway_generation.peek().wrapping_add(1);
    state.gateway_generation.set(generation);
    state.data.set(crate::empty_snapshot());
    state.loaded.set(false);
    crate::client::forget_identity();
    state.gateway.set(None);
    state.connected.set(false);
    state.outage.set(None);
    state.status.set(String::new());
    state.error.set(None);
    state.setup.set(false);
    Ok(())
}

#[component]
pub(crate) fn GatewaySetup() -> Element {
    let status = use_resource(status);
    match &*status.read() {
        None => {
            rsx! { PageFrame { icon: IconName::Terminal, title: "Choose your gateway", description: "Checking how this client is set up…" } }
        }
        Some(Err(report)) => rsx! {
            PageFrame { icon: IconName::Terminal, title: "Choose your gateway", description: "Gateway setup could not start.",
                ErrorNotice { report: report.clone(), title: "Gateway setup unavailable".to_string() }
            }
        },
        Some(Ok(current)) => rsx! { SetupForm { current: current.clone() } },
    }
}

#[component]
fn SetupForm(current: SetupStatus) -> Element {
    let state = use_context::<State>();
    let navigator = use_navigator();
    let saved_ssh = match &current.active {
        Some(GatewayTarget::Ssh { endpoint }) => Some(endpoint.clone()),
        _ => None,
    };
    let mut kind = use_signal(|| if saved_ssh.is_some() { "ssh" } else { "local" }.to_owned());
    let mut endpoint = use_signal(|| saved_ssh.clone().unwrap_or_default());
    let mut at = use_signal(|| Part::Place);
    let mut check = use_signal(|| Check::Idle);
    // Whether this address's host key had to be reviewed: Back passes over
    // a host that was already known.
    let mut reviewed = use_signal(|| false);
    // Why the saved gateway could not be used, until someone tries again.
    let mut problem = use_signal(|| current.problem.clone());
    let radios = use_id();
    // Open at once: this page exists only to choose a gateway.
    let mut dialog = use_signal(|| true);
    // Leaving setup is only possible once a gateway is configured.
    let can_cancel = !current.required();
    let ssh = kind() == "ssh";
    let parts = Part::all(ssh);
    let shown = at();
    let index = parts.iter().position(|part| *part == shown).unwrap_or(0);
    let busy = matches!(check(), Check::Checking);
    let availability = Availability::enabled_when(!busy);
    let mut run = move |from: Part, work: std::pin::Pin<Box<dyn Future<Output = Check>>>| {
        problem.set(None);
        check.set(Check::Checking);
        spawn(async move {
            let result = work.await;
            if matches!(result, Check::ReviewKeys(_)) {
                reviewed.set(true);
            }
            at.set(result.next_part(from));
            check.set(result);
        });
    };
    let mut save = move |target: GatewayTarget| {
        problem.set(None);
        check.set(Check::Checking);
        spawn(async move {
            if let Err(report) = finish(state, target).await {
                check.set(Check::Failed(report));
            } else {
                navigator.push(crate::route::Route::Workspace {});
            }
        });
    };
    let choose = use_callback(move |part: Part| {
        if !matches!(*check.peek(), Check::Checking) {
            at.set(part);
        }
    });
    let pinned_endpoint = match (current.pinned, current.active.clone()) {
        (true, Some(GatewayTarget::Ssh { endpoint })) => Some(endpoint),
        _ => None,
    };
    let saved_problem = problem();
    rsx! { PageFrame { icon: IconName::Terminal, title: "Choose your gateway", description: "The gateway runs your agents and holds their policy. Pick where it lives before this client connects to anything.",
        if !dialog() {
            if let Some(endpoint) = pinned_endpoint.clone() {
                Alert { title: rsx! { "Started with --remote" }, "This session uses {endpoint}. Saving here replaces it and sets the default for later sessions." }
            }
            if cfg!(target_arch = "wasm32") {
                Alert { title: rsx! { "Set up through the web server" }, "The Agent 206 web server makes the SSH connection, with its own OpenSSH keys and known hosts. This browser never receives a key." }
            }
            if let Some(report) = saved_problem.clone() {
                ErrorNotice { report, title: "The saved gateway could not be used".to_string() }
            }
            Cluster { Button { variant: ButtonVariant::Primary, aria_haspopup: "dialog", onclick: move |_| dialog.set(true), "Choose a gateway…" } }
        }
        Dialog { open: dialog(), title: rsx! { "Gateway setup" }, size: DialogSize::Lg, scrollable: true,
            // A client with a gateway may keep it; one without stays on this page.
            onclose: move |_| if can_cancel { let mut setup = state.setup; setup.set(false); } else { dialog.set(false); },
            footer: rsx! {
                Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(!busy && index > 0),
                    onclick: move |_| at.set(shown.back(ssh, reviewed())),
                    "Back" }
                match shown {
                    Part::Place => rsx! {
                        Button { variant: ButtonVariant::Primary, availability: availability.clone(),
                            onclick: move |_| at.set(if ssh { Part::Address } else { Part::Connect }), "Next" }
                    },
                    Part::Address => rsx! {
                        Button { variant: ButtonVariant::Primary, availability: if endpoint().trim().is_empty() { Availability::Disabled } else { availability.clone() }, busy,
                            onclick: move |_| {
                                let endpoint = endpoint().trim().to_owned();
                                run(Part::Address, Box::pin(async move { Check::from(backend::probe(endpoint).await) }));
                            },
                            "Check connection" }
                    },
                    Part::Host => rsx! {
                        if let Check::ReviewKeys(_) = check() {
                            Button { variant: ButtonVariant::Ghost, availability: availability.clone(),
                                onclick: move |_| { check.set(Check::Idle); reviewed.set(false); at.set(Part::Address); }, "None match" }
                        } else if let Check::Ready(_) = check() {
                            Button { variant: ButtonVariant::Primary, availability: availability.clone(),
                                onclick: move |_| at.set(Part::Connect), "Next" }
                        }
                    },
                    Part::Connect => rsx! {
                        if ssh {
                            Button { variant: ButtonVariant::Primary, availability: if matches!(check(), Check::Ready(_)) { availability.clone() } else { Availability::Disabled }, busy,
                                onclick: move |_| save(GatewayTarget::Ssh { endpoint: endpoint().trim().to_owned() }),
                                "Save and connect" }
                        } else {
                            Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy,
                                onclick: move |_| save(GatewayTarget::Local),
                                if cfg!(target_arch = "wasm32") { "Use the web server's computer" } else { "Use this computer" } }
                        }
                    },
                }
                if can_cancel {
                    Button { variant: ButtonVariant::Ghost, onclick: move |_| { let mut setup = state.setup; setup.set(false); }, "Keep current gateway" }
                }
            },
            Stack {
                if let Some(endpoint) = pinned_endpoint {
                    Alert { title: rsx! { "Started with --remote" }, "This session uses {endpoint}. Saving here replaces it and sets the default for later sessions." }
                }
                if cfg!(target_arch = "wasm32") {
                    Alert { title: rsx! { "Set up through the web server" }, "The Agent 206 web server makes the SSH connection, with its own OpenSSH keys and known hosts. This browser never receives a key." }
                }
                if let Some(report) = saved_problem {
                    ErrorNotice { report, title: "The saved gateway could not be used".to_string() }
                }
                Steps { label: name!("Gateway setup steps"),
                    for part in parts.iter().copied() {
                        PartStep { key: "{part:?}", part, current: part == shown, state: part.state(shown, &check()),
                            hint: part_hint(part, ssh, &endpoint(), &check(), reviewed()),
                            reachable: part != shown && part.reachable(shown, &check(), ssh), onchoose: choose }
                    }
                }
                Text { tag: HtmlTag::H3, type_role: TypeRole::Title, "Step {index + 1} of {parts.len()}: {shown.title()}" }
                match shown {
                    Part::Place => rsx! {
                        CheckGroup { legend: rsx! { "Where should Agent 206 connect?" },
                            radios: RadioChoice { name: radios, value: Some(kind()), onchange: Some(EventHandler::new(move |value: String| { kind.set(value); check.set(Check::Idle); reviewed.set(false); })) },
                            Radio { value: "local", availability: availability.clone(), label: rsx! { if cfg!(target_arch = "wasm32") { "The computer running the web server" } else { "This computer" } }, hint: rsx! { "Start a gateway there with this profile when needed." } }
                            Radio { value: "ssh", availability: availability.clone(), label: rsx! { "A remote gateway over SSH" }, hint: rsx! { "Use an installed agent206 on another machine through OpenSSH, with strict host key checking." } }
                        }
                    },
                    Part::Address => rsx! {
                        Field { label: rsx! { "SSH endpoint" }, hint: rsx! { "ssh://user@host or ssh://user@host:port. OpenSSH keys and agent are used; passwords are not stored." },
                            Input { value: ReadSignal::from(endpoint), placeholder: "ssh://user@host", oninput: move |v: String| { endpoint.set(v); check.set(Check::Idle); reviewed.set(false); } }
                        }
                        CheckOutcome { check: check(), doing: "Checking the connection…", failed: "Could not reach this gateway" }
                    },
                    Part::Host => rsx! {
                        match check() {
                            Check::ReviewKeys(keys) => rsx! {
                                Alert { tone: AlertTone::Warning, title: rsx! { "Verify this host before trusting it" },
                                    p { "This host is not in your known hosts. Compare a fingerprint with one obtained from the server's administrator or console (for example `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`). Trust it only if they match." }
                                }
                                DescriptionList { layout: DlLayout::Stacked, divided: true,
                                    for key in keys.iter() {
                                        DescriptionItem { key: "{key.fingerprint}", term: rsx! { "{key.algorithm}" },
                                            Stack {
                                                Text { utilities: vec![Utility::Mono, Utility::BreakAnywhere], "{key.fingerprint}" }
                                                // Trust only the key the user verified, never the whole scan.
                                                TrustKey { fingerprint: key.fingerprint.clone(), availability: availability.clone(),
                                                    ontrust: move |fingerprint: String| {
                                                        let endpoint = endpoint().trim().to_owned();
                                                        run(Part::Host, Box::pin(async move { Check::from(backend::trust(endpoint, fingerprint).await) }));
                                                    } }
                                            }
                                        }
                                    }
                                }
                            },
                            Check::Ready(_) => rsx! { Text { tone: TextTone::Muted, "This host's key is verified." } },
                            other => rsx! { CheckOutcome { check: other, doing: "Trusting this host…", failed: "Could not trust this host" } },
                        }
                    },
                    Part::Connect => rsx! {
                        if let (true, Check::Ready(version)) = (ssh, check()) {
                            Alert { tone: AlertTone::Success, title: rsx! { "Gateway reachable" }, "Host key verified. Remote reports: {version}" }
                        } else if !ssh {
                            p { if cfg!(target_arch = "wasm32") { "The web server's computer starts a gateway with its profile when one is needed." } else { "This computer starts a gateway with this profile when one is needed." } }
                        }
                        CheckOutcome { check: if matches!(check(), Check::Ready(_)) { Check::Idle } else { check() }, doing: "Connecting…", failed: "Could not use this gateway" }
                        Text { tone: TextTone::Muted, "Next, Get started walks through the gateway's encrypted vault, an authenticator, pairing and a model provider. Choosing a location alone does not secure it." }
                    },
                }
            }
        }
    } }
}

/// What a step says under its title.
fn part_hint(
    part: Part,
    ssh: bool,
    endpoint: &str,
    check: &Check,
    reviewed: bool,
) -> Option<String> {
    match part {
        Part::Place => Some(if ssh { "Over SSH" } else { "This computer" }.to_owned()),
        Part::Address => (!endpoint.trim().is_empty()).then(|| endpoint.trim().to_owned()),
        Part::Host => match check {
            Check::Ready(_) if reviewed => Some("Verified".to_owned()),
            Check::Ready(_) => Some("Already known".to_owned()),
            Check::ReviewKeys(_) => Some("Needs your check".to_owned()),
            _ => None,
        },
        Part::Connect => None,
    }
}

/// One part in the list of steps; a part already passed can be opened again.
#[component]
fn PartStep(
    part: Part,
    current: bool,
    state: StepState,
    hint: Option<String>,
    reachable: bool,
    onchoose: Callback<Part>,
) -> Element {
    let choose = use_callback(move |()| onchoose.call(part));
    rsx! { Step { state, current,
    action: if reachable || current { StepAction::Button(choose) } else { StepAction::None },
    hint: hint.map(|hint| rsx! { "{hint}" }),
    "{part.title()}" } }
}

/// A button that trusts one host key; its handler is made once, not per render.
#[component]
fn TrustKey(
    fingerprint: String,
    availability: Availability,
    ontrust: EventHandler<String>,
) -> Element {
    rsx! { Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, availability,
    onclick: move |_| ontrust.call(fingerprint.clone()),
    "This fingerprint matches" } }
}

/// The progress or failure of the last check, if there is one to show.
#[component]
fn CheckOutcome(check: Check, doing: &'static str, failed: &'static str) -> Element {
    match check {
        Check::Checking => rsx! { Text { tone: TextTone::Muted, role: "status", "{doing}" } },
        Check::Failed(report) => rsx! { ErrorNotice { report, title: failed.to_string() } },
        Check::Idle | Check::ReviewKeys(_) | Check::Ready(_) => rsx! {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Check {
        Check::ReviewKeys(vec![HostKey {
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
            entry: "host ssh-ed25519 AAAA".into(),
        }])
    }

    #[test]
    fn a_remote_gateway_takes_four_steps_and_says_why_the_saved_one_failed() {
        crate::route::tests::configured();
        let html = crate::route::tests::render_page(crate::empty_snapshot(), || {
            rsx! { SetupForm { current: SetupStatus {
                active: Some(GatewayTarget::Ssh { endpoint: "ssh://me@gateway".into() }),
                pinned: false,
                problem: Some(ErrorReport::new(a206_core::ErrorKind::Internal, "the host went away")),
            } } }
        });
        assert!(html.contains("value=\"ssh\" checked"), "{html}");
        assert!(html.contains("Step 1 of 4: Where it runs"), "{html}");
        for title in ["SSH address", "Verify the host", "Connect"] {
            assert!(html.contains(title), "{title} is listed: {html}");
        }
        // The address already saved is shown under its step.
        assert!(html.contains("ssh://me@gateway"), "{html}");
        assert!(
            html.contains("The saved gateway could not be used"),
            "{html}"
        );
        assert!(html.contains("Keep current gateway"), "{html}");
    }

    #[test]
    fn back_passes_over_a_host_that_was_already_known() {
        assert_eq!(Part::Connect.back(true, false), Part::Address);
        assert_eq!(Part::Connect.back(true, true), Part::Host);
        assert_eq!(Part::Host.back(true, true), Part::Address);
        assert_eq!(Part::Address.back(true, false), Part::Place);
        assert_eq!(Part::Connect.back(false, false), Part::Place);
        assert_eq!(Part::Place.back(true, true), Part::Place);
        assert_eq!(
            part_hint(Part::Host, true, "", &Check::Ready("1".into()), false).as_deref(),
            Some("Already known")
        );
    }

    #[test]
    fn a_check_moves_on_to_the_part_it_settles() {
        assert_eq!(keys().next_part(Part::Address), Part::Host);
        assert_eq!(
            Check::Ready("1".into()).next_part(Part::Address),
            Part::Connect
        );
        assert_eq!(
            Check::Ready("1".into()).next_part(Part::Host),
            Part::Connect
        );
        let failed = Check::Failed(ErrorReport::new(a206_core::ErrorKind::Internal, "no"));
        assert_eq!(failed.next_part(Part::Address), Part::Address);
        assert_eq!(failed.next_part(Part::Host), Part::Host);
    }

    #[test]
    fn steps_show_what_is_finished_and_what_failed() {
        let failed = Check::Failed(ErrorReport::new(a206_core::ErrorKind::Internal, "no"));
        assert_eq!(
            Part::Place.state(Part::Place, &Check::Idle),
            StepState::Upcoming
        );
        assert_eq!(
            Part::Place.state(Part::Address, &Check::Idle),
            StepState::Complete
        );
        assert_eq!(
            Part::Address.state(Part::Address, &failed),
            StepState::Failed
        );
        assert_eq!(
            Part::Address.state(Part::Host, &keys()),
            StepState::Complete
        );
        assert_eq!(Part::Host.state(Part::Host, &keys()), StepState::Upcoming);
        assert_eq!(
            Part::Host.state(Part::Connect, &Check::Ready("1".into())),
            StepState::Complete
        );
        assert_eq!(
            Part::Connect.state(Part::Connect, &Check::Ready("1".into())),
            StepState::Upcoming
        );
        // Only parts already passed, or finished, can be opened again.
        assert!(Part::Place.reachable(Part::Address, &Check::Idle, true));
        assert!(!Part::Host.reachable(Part::Address, &Check::Idle, true));
        assert!(!Part::Connect.reachable(Part::Place, &Check::Idle, false));
        // Connecting can be reopened while the check behind it still holds.
        let ready = Check::Ready("1".into());
        assert!(Part::Connect.reachable(Part::Address, &ready, true));
        assert!(!Part::Connect.reachable(Part::Address, &Check::Idle, true));
        // A local gateway has no address or host to check.
        assert_eq!(Part::all(false), &[Part::Place, Part::Connect]);
    }
}
