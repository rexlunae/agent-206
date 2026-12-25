//! The vault panel: what the broker reports, the form of the flow in
//! progress and its actions, then agent access and credentials.
use super::{
    Failure, Flow, Offer, ProviderKey, Task, agent_access::AgentAccessControl, credential_policy,
    credentials, known, migration, offer, panel::Panel, take,
};
use crate::error::ErrorNotice;
use crate::vault_backend::{Session, Target};
use crate::welcome::VaultProgress;
use a206_vault_channel::{Secret as WireSecret, Status as BrokerStatus};
use fc_dioxus::prelude::*;

/// The panel's typed secrets and the create form's problem. Secrets live
/// only in their fields until a submit takes them.
#[derive(Clone, Copy, PartialEq)]
struct Forms {
    password: Signal<String>,
    confirm: Signal<String>,
    code: Signal<String>,
    mismatch: Signal<Option<&'static str>>,
}
impl Forms {
    /// Discard everything typed, before another flow starts or this one ends.
    fn clear(self) {
        take(self.password);
        take(self.confirm);
        take(self.code);
    }
}

/// A new panel on `target` with nothing reported yet.
fn use_panel(target: &Target, allow_totp_removal: bool) -> Panel {
    let target = target.clone();
    Panel {
        allow_totp_removal,
        session: use_signal(|| Session::open(target)),
        status: use_signal(|| None),
        failure: use_signal(|| None),
        warning: use_signal(|| None),
        poll_failure: use_signal(|| None),
        notice: use_signal(|| None),
        busy: use_signal(|| false),
        interactive_busy: use_signal(|| false),
        flow: use_signal(|| Flow::Idle),
        held: use_signal(|| None),
        enrollment: use_signal(|| None),
        import_review: use_signal(|| None),
        import_totp: use_signal(|| false),
        import_result: use_signal(|| None),
        credential_page: use_signal(|| None),
        credential_failure: use_signal(|| None),
        credential_read_failure: use_signal(|| None),
        key_editor: use_signal(|| false),
        destination_editor: use_signal(|| None),
        policy_editor: use_signal(|| None),
        agent_list: use_signal(|| None),
        delete_credential: use_signal(|| None),
        progress: VaultProgress::listener(),
    }
}

/// Gateway stop/restart and locks from another client revoke pairings.
/// Refresh without erasing an action's outcome, and serialize with submits
/// because the encrypted channel uses ordered nonces. A failed connection
/// stops polling until the user explicitly retries.
fn use_polling(panel: Panel, #[cfg_attr(target_arch = "wasm32", allow(unused))] target: &Target) {
    #[cfg(not(target_arch = "wasm32"))]
    let target = target.clone();
    use_future(move || {
        #[cfg(not(target_arch = "wasm32"))]
        let target = target.clone();
        async move {
            let mut panel = panel;
            loop {
                futures_timer::Delay::new(crate::welcome::VAULT_POLL).await;
                if !*panel.busy.peek() && panel.status.peek().is_some() {
                    panel.busy.set(true);
                    #[cfg(not(target_arch = "wasm32"))]
                    panel.poll(&target).await;
                    #[cfg(target_arch = "wasm32")]
                    panel.refresh().await;
                    panel.busy.set(false);
                }
            }
        }
    });
}

/// What `panel`'s broker reports makes possible, as `panel` allows it.
fn offered(panel: Panel) -> Offer {
    (panel.status)()
        .as_ref()
        .map(|status| offer(status, panel.allow_totp_removal))
        .unwrap_or_default()
}

fn availability(panel: Panel) -> Availability {
    Availability::enabled_when(!(panel.busy)())
}

#[component]
pub(super) fn VaultPanel(
    target: Target,
    allow_totp_removal: bool,
    #[props(default)] provider: Option<ProviderKey>,
    #[props(default)] onsaved: Option<EventHandler<String>>,
    #[props(default)] flows_in_dialog: bool,
) -> Element {
    let panel = use_panel(&target, allow_totp_removal);
    // Reads only through `peek`, so this runs once, after the first render.
    use_effect(move || panel.check());
    use_polling(panel, &target);
    let forms = Forms {
        password: use_signal(String::new),
        confirm: use_signal(String::new),
        code: use_signal(String::new),
        mismatch: use_signal(|| None),
    };
    // Leave removal once the broker no longer allows it.
    use_effect(move || {
        if (panel.flow)() == Flow::RemoveTotp && !offered(panel).remove_totp {
            panel.cancel();
        }
    });
    let status = (panel.status)();
    let unlocked = status.as_ref().is_some_and(|s| s.unlocked);
    // Setting the vault up, step by step, in a dialog of its own.
    let mut setting_up = use_signal(|| false);
    let flow = (panel.flow)();
    let in_dialog = flows_in_dialog && (setting_up() || flow != Flow::Idle);
    let visible_import_review =
        status.as_ref().is_some_and(|s| !s.exists) && panel.import_review.read().is_some();
    crate::overlays::DialogBusy::use_guard(
        in_dialog
            || flow != Flow::Idle
            || (panel.interactive_busy)()
            || (panel.key_editor)()
            || panel.destination_editor.read().is_some()
            || panel.policy_editor.read().is_some()
            || panel.agent_list.read().is_some()
            || panel.delete_credential.read().is_some()
            || visible_import_review,
    );
    let close = move |_| {
        // The broker answers before anything else happens on this panel.
        if (panel.busy)() {
            return;
        }
        forms.clear();
        if *panel.flow.peek() != Flow::Idle {
            panel.cancel();
        }
        setting_up.set(false);
    };
    rsx! {
        // Enter in the password field unlocks (keyboard.js).
        Card { variant: CardVariant::Feature, "data-a206-default-scope": "true",
            CardHeader { CardTitle { "Vault" } StatusBadge { status: status.clone() } }
            CardBody {
                VaultState { panel, forms }
                if !in_dialog { PanelNotices { panel } }
                if !flows_in_dialog {
                    FlowFields { panel, forms }
                } else if !in_dialog && offered(panel).unlock {
                    SecretField { label: "Vault password", value: forms.password, autocomplete: "current-password", autofocus: true }
                }
            }
            CardFooter {
                if flows_in_dialog {
                    CardActions { panel, forms, onsetup: move |_| { forms.clear(); setting_up.set(true); } }
                } else {
                    FlowActions { panel, forms }
                }
            }
        }
        if in_dialog {
            if setting_up() {
                VaultSetup { panel, forms, onclose: close }
            } else {
                FlowDialog { panel, forms, onclose: close }
            }
        }
        if (panel.flow)() == Flow::Idle {
            AgentAccessControl {
                enabled: status.as_ref().filter(|s| s.unlocked).and_then(|s| s.agent_access),
                availability: availability(panel),
                onrequest: move |enabled| { forms.clear(); panel.start(Task::SetAgentAccess(enabled)); },
            }
        }
        Notice { failure: (panel.credential_failure)() }
        Notice { failure: (panel.credential_read_failure)() }
        if unlocked {
            credentials::Credentials { panel, provider, onselect: onsaved,
                onread: move |after| panel.read_credentials(after),
                onadd: move |input| panel.add_key(input, onsaved),
                onchange: move |(name, disabled)| panel.start(Task::SetCredentialDisabled { name, disabled }),
                ondestinations: move |(name, destinations)| panel.start(Task::SetCredentialDestinations { name, destinations }),
            }
        }
    }
}

/// The vault's state at a glance.
#[component]
fn StatusBadge(status: Option<BrokerStatus>) -> Element {
    let (label, tone) = match &status {
        None => ("Checking", BadgeTone::Neutral),
        Some(s) if !s.exists => ("No vault", BadgeTone::Warning),
        Some(s) if !s.unlocked => ("Locked", BadgeTone::Warning),
        Some(_) => ("Unlocked", BadgeTone::Success),
    };
    rsx! { Badge { tone, dot: true, "{label}" } }
}

/// A failure with its title, when there is one.
#[component]
fn Notice(failure: Option<Failure>) -> Element {
    match failure {
        Some(Failure { title, report }) => rsx! { ErrorNotice { report, title } },
        None => rsx! {},
    }
}

/// What the broker reports, what to do next, and importing a RustyClaw
/// vault or its connections.
#[component]
fn VaultState(panel: Panel, forms: Forms) -> Element {
    let tasks = crate::tasks::Tasks::listener();
    let Some(status) = (panel.status)() else {
        if (panel.failure)().is_none() && (panel.poll_failure)().is_none() {
            return rsx! { Text { tone: TextTone::Muted, role: "status", "Checking the vault…" } };
        }
        return rsx! {};
    };
    let enrolled = status.unlocked && status.totp_enrolled == Some(true);
    rsx! {
        DescriptionList {
            DescriptionItem { term: rsx! { "Encrypted vault" }, if status.exists { "Created" } else { "Not created yet" } }
            DescriptionItem { term: rsx! { "Two-factor authentication" }, "{known(status.totp_enrolled)}" }
            DescriptionItem { term: rsx! { "Agent credential access" }, "{known(status.agent_access)}" }
            DescriptionItem { term: rsx! { "Gateway pairing" }, "{known(status.gateway_paired)}" }
        }
        if status.unlocked && status.totp_enrolled == Some(false) {
            Alert { tone: AlertTone::Warning, title: rsx! { "Verify an authenticator next" }, "Your vault is encrypted. Set up two-factor authentication and confirm a code before considering enrollment complete. Agent credential access stays off by default." }
        }
        if enrolled && !panel.allow_totp_removal {
            Text { tone: TextTone::Muted, "Network web sign-in needs an enrolled authenticator. Removal is available only through the desktop, a confirmed loopback web server or the trusted CLI after arranging access." }
        }
        if enrolled && status.gateway_paired == Some(true) {
            Alert { tone: AlertTone::Success, title: rsx! { "Vault enrollment verified" }, "Encryption is active, an authenticator is enrolled, and the gateway holds a current pairing. Lock and unlock once to check your recovery workflow. Restarting the gateway requires pairing it again." }
        }
        if !status.exists && (panel.flow)() == Flow::Idle {
            migration::Migration { panel,
                onpreview: move |source| { forms.clear(); panel.preview_import(source); },
                onapply: move |(source_password, source_code)| { forms.clear(); panel.apply_import(source_password, source_code); },
                oncancel: move |_| panel.cancel_import(),
            }
        } else if enrolled {
            Alert { title: rsx! { "Optional: bring over your connections" },
                p { "Preview RustyClaw provider and messenger settings separately. Choose each item before importing." }
                Cluster { Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| crate::tasks::open(tasks, crate::tasks::Task::Import), "Review connection settings" } }
                p { "Migration does not activate foreign hooks, extensions, permissions, or model choices." }
            }
        }
    }
}

/// The last action's outcome and any failures to read the vault.
#[component]
fn PanelNotices(panel: Panel) -> Element {
    rsx! {
        if let Some(message) = (panel.notice)() {
            Alert { tone: AlertTone::Success, urgency: Urgency::Polite, "{message}" }
        }
        if let Some(applied) = (panel.import_result)() {
            if let Some(path) = applied.receipt { Text { tone: TextTone::Muted, "Vault import receipt: {path.display()}" } }
            if let Some(report) = applied.receipt_error { ErrorNotice { report, title: "Vault imported; receipt not confirmed".to_string() } }
        }
        Notice { failure: (panel.failure)() }
        Notice { failure: (panel.warning)() }
        Notice { failure: (panel.poll_failure)() }
    }
}

/// What a step-up asks the user to confirm.
fn step_up_prompt(task: &Task) -> &'static str {
    match task {
        Task::Pair => "Confirm it is you before pairing the gateway.",
        Task::Enroll => "Confirm it is you before enrolling an authenticator.",
        Task::AddCredential => "Confirm it is you before adding an API key.",
        Task::DeleteCredential { .. } => {
            "Confirm it is you before permanently deleting this credential."
        }
        Task::SetAgentAccess(true) => "Confirm it is you before enabling agent credential access.",
        Task::SetAgentAccess(false) => {
            "Confirm it is you before disabling agent credential access."
        }
        Task::SetCredentialDisabled { disabled: true, .. } => {
            "Confirm it is you before disabling this credential."
        }
        Task::SetCredentialDisabled {
            disabled: false, ..
        } => "Confirm it is you before enabling this credential.",
        Task::SetCredentialDestinations { .. } => {
            "Confirm it is you before replacing this credential's permitted destinations."
        }
        Task::SetCredentialPolicy { .. } => {
            "Confirm it is you before changing this credential's policy."
        }
        Task::SetAgentList { .. } => {
            "Confirm it is you before changing which agents hold this credential."
        }
    }
}

/// What a step-up is for, with the change it confirms.
#[component]
fn StepUpDetails(task: Task) -> Element {
    rsx! {
        p { "{step_up_prompt(&task)}" }
        match task {
            Task::SetCredentialPolicy { name, policy } => rsx! {
                Text { tag: HtmlTag::Code, prewrap: true, break_anywhere: true, "{name:?}" }
                credential_policy::PolicySummary { policy }
            },
            Task::SetCredentialDisabled { name, .. } => rsx! { code { "{name}" } },
            Task::DeleteCredential { name } => rsx! { Text { tag: HtmlTag::Code, prewrap: true, break_anywhere: true, "{name:?}" } },
            Task::SetCredentialDestinations { name, destinations } => rsx! {
                code { "{name}" }
                p { "New permitted destinations:" }
                if destinations.is_empty() { p { "None: brokered use will be refused." } }
                for destination in destinations { p { code { "{destination}" } } }
            },
            Task::SetAgentList { name, expected, agents, .. } => rsx! {
                Text { tag: HtmlTag::Code, prewrap: true, break_anywhere: true, "{name:?}" }
                for line in a206_vault_channel::panel::list_changes(&expected, &agents) { p { "{line}" } }
            },
            Task::Pair | Task::Enroll | Task::AddCredential | Task::SetAgentAccess(_) => rsx! {},
        }
    }
}

/// A secret field bound to `value`: the vault password, or a one-time code.
#[component]
fn SecretField(
    label: &'static str,
    #[props(default)] hint: Option<&'static str>,
    value: Signal<String>,
    autocomplete: &'static str,
    /// Take focus when it appears and nothing else has it (keyboard.js).
    #[props(default)]
    autofocus: bool,
) -> Element {
    let mut value = value;
    let password = autocomplete.ends_with("password");
    rsx! {
        Field { label: rsx! { "{label}" }, hint: hint.map(|hint| rsx! { "{hint}" }),
            if password {
                Input { r#type: InputType::Password, value: ReadSignal::from(value), oninput: move |v| value.set(v), autocomplete, "autofocus": autofocus.then_some("true") }
            } else {
                Input { value: ReadSignal::from(value), oninput: move |v| value.set(v), autocomplete, inputmode: "numeric", "autofocus": autofocus.then_some("true") }
            }
        }
    }
}

/// The fields the flow in progress asks for.
#[component]
fn FlowFields(panel: Panel, forms: Forms) -> Element {
    let Forms {
        mut password,
        mut confirm,
        code,
        mut mismatch,
    } = forms;
    let offer = offered(panel);
    let enrolled = (panel.status)()
        .as_ref()
        .is_some_and(|s| s.totp_enrolled == Some(true));
    match (panel.flow)() {
        Flow::RemoveTotp => rsx! {
            if offer.remove_totp {
                TotpRemoval { availability: availability(panel), onremove: move |(password, code)| panel.remove_totp(password, code), onkeep: move |_| panel.cancel() }
            }
        },
        Flow::UnlockCode => rsx! {
            SecretField { label: "Authenticator code", hint: "This vault has two-factor authentication. Enter the current code from your app.", value: code, autocomplete: "one-time-code" }
        },
        Flow::StepUp(task) => rsx! {
            StepUpDetails { task }
            if enrolled {
                SecretField { label: "Authenticator code", value: code, autocomplete: "one-time-code" }
            } else {
                SecretField { label: "Vault password", value: password, autocomplete: "current-password" }
            }
        },
        Flow::Confirm => rsx! {
            if let Some(enrollment) = panel.enrollment.read().as_ref() {
                {crate::totp_enrollment::view(enrollment.otpauth_url.expose(), enrollment.manual_key.expose(), &enrollment.graphic)}
            }
            SecretField { label: "Code from the app", value: code, autocomplete: "one-time-code" }
        },
        Flow::Idle => rsx! {
            if offer.create {
                Field { label: rsx! { "New vault password" }, hint: rsx! { "It encrypts every credential. It cannot be recovered if lost." },
                    Input { r#type: InputType::Password, value: ReadSignal::from(password), oninput: move |v| { password.set(v); mismatch.set(None); }, autocomplete: "new-password" }
                }
                Field { label: rsx! { "Repeat password" }, error: mismatch().map(|m| rsx! { "{m}" }),
                    Input { r#type: InputType::Password, invalid: mismatch().is_some(), value: ReadSignal::from(confirm), oninput: move |v| { confirm.set(v); mismatch.set(None); }, autocomplete: "new-password" }
                }
            }
            if offer.unlock {
                SecretField { label: "Vault password", value: password, autocomplete: "current-password" }
            }
        },
    }
}

/// The actions of the flow in progress.
#[component]
fn FlowActions(panel: Panel, forms: Forms) -> Element {
    let Forms { password, code, .. } = forms;
    let busy = (panel.busy)();
    let availability = availability(panel);
    let offer = offered(panel);
    let enrolled = (panel.status)()
        .as_ref()
        .is_some_and(|s| s.totp_enrolled == Some(true));
    let cancel = rsx! {
        Button { variant: ButtonVariant::Ghost, availability: availability.clone(), onclick: move |_| { forms.clear(); panel.cancel(); }, "Cancel" }
    };
    match (panel.flow)() {
        Flow::RemoveTotp => rsx! {},
        Flow::UnlockCode => rsx! {
            Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy,
                onclick: move |_| {
                    let code = take(code);
                    // The password was held only for this retry.
                    match panel.take_held() {
                        Some(password) => panel.unlock(password, Some(code), false),
                        None => panel.cancel(),
                    }
                },
                "Unlock" }
            {cancel}
        },
        Flow::StepUp(task) => rsx! {
            Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy,
                onclick: move |_| {
                    if enrolled {
                        panel.step_up(task.clone(), None, Some(take(code)));
                    } else {
                        panel.step_up(task.clone(), Some(WireSecret::new(take(password))), None);
                    }
                },
                "Continue" }
            {cancel}
        },
        Flow::Confirm => rsx! {
            Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy,
                onclick: move |_| panel.confirm(take(code)), "Confirm enrollment" }
            {cancel}
        },
        Flow::Idle => rsx! {
            OpenVault { panel, forms }
            if offer.pair {
                Button { variant: ButtonVariant::Secondary, availability: availability.clone(), onclick: move |_| panel.start(Task::Pair), "Pair gateway" }
            }
            if offer.enroll {
                Button { variant: ButtonVariant::Secondary, availability: availability.clone(), onclick: move |_| panel.start(Task::Enroll), "Set up two-factor" }
            }
            if offer.remove_totp && !(panel.key_editor)() && (panel.destination_editor)().is_none() && (panel.policy_editor)().is_none() && (panel.agent_list)().is_none() && (panel.delete_credential)().is_none() {
                Button { variant: ButtonVariant::Secondary, availability: availability.clone(), onclick: move |_| { forms.clear(); panel.request_totp_removal(); }, "Remove two-factor" }
            }
            if offer.lock {
                Button { variant: ButtonVariant::Secondary, availability: availability.clone(), onclick: move |_| panel.lock(), "Lock vault" }
            }
            Button { variant: ButtonVariant::Ghost, availability, onclick: move |_| panel.check(), "Check again" }
        },
    }
}

/// Create the vault from the two password fields, or unlock it, whichever
/// the broker offers.
#[component]
fn OpenVault(panel: Panel, forms: Forms) -> Element {
    let Forms {
        password,
        confirm,
        mut mismatch,
        ..
    } = forms;
    let offer = offered(panel);
    let busy = (panel.busy)();
    rsx! {
        if offer.create {
            Button { variant: ButtonVariant::Primary, availability: availability(panel), busy,
                onclick: move |_| {
                    let (first, second) = (take(password), take(confirm));
                    if first.is_empty() {
                        mismatch.set(Some("Enter a password."));
                    } else if first != second {
                        mismatch.set(Some("The passwords do not match."));
                    } else {
                        panel.unlock(WireSecret::new(first), None, true);
                    }
                },
                "Create vault" }
        }
        if offer.unlock {
            Button { variant: ButtonVariant::Primary, availability: availability(panel), busy,
                onclick: move |_| panel.unlock(WireSecret::new(take(password)), None, false), "Unlock vault" }
        }
    }
}

/// The card's actions when its flows open in dialogs: setting the vault up
/// opens its steps; unlocking stays on the card.
#[component]
fn CardActions(panel: Panel, forms: Forms, onsetup: EventHandler<()>) -> Element {
    let availability = availability(panel);
    let offer = offered(panel);
    let busy = (panel.busy)();
    let password = forms.password;
    rsx! {
        if offer.create {
            Button { variant: ButtonVariant::Primary, availability: availability.clone(), aria_haspopup: "dialog", onclick: move |_| onsetup.call(()), "Create vault…" }
        }
        if offer.unlock {
            Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy, "data-a206-default-action": "true",
                onclick: move |_| panel.unlock(WireSecret::new(take(password)), None, false), "Unlock vault" }
        }
        if offer.enroll {
            Button { variant: ButtonVariant::Secondary, availability: availability.clone(), aria_haspopup: "dialog", onclick: move |_| onsetup.call(()), "Set up two-factor…" }
        }
        if offer.pair {
            Button { variant: ButtonVariant::Secondary, availability: availability.clone(), onclick: move |_| panel.start(Task::Pair), "Pair gateway" }
        }
        if offer.remove_totp && !(panel.key_editor)() && (panel.destination_editor)().is_none() && (panel.policy_editor)().is_none() && (panel.agent_list)().is_none() && (panel.delete_credential)().is_none() {
            Button { variant: ButtonVariant::Secondary, availability: availability.clone(), onclick: move |_| { forms.clear(); panel.request_totp_removal(); }, "Remove two-factor…" }
        }
        if offer.lock {
            Button { variant: ButtonVariant::Secondary, availability: availability.clone(), onclick: move |_| panel.lock(), "Lock vault" }
        }
        Button { variant: ButtonVariant::Ghost, availability, onclick: move |_| panel.check(), "Check again" }
    }
}

/// The parts of setting up a vault, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SetupPart {
    Vault,
    Authenticator,
    Pairing,
    Done,
}
impl SetupPart {
    const STEPS: [Self; 3] = [Self::Vault, Self::Authenticator, Self::Pairing];
    fn title(self) -> &'static str {
        match self {
            Self::Vault => "Create the vault",
            Self::Authenticator => "Add an authenticator",
            Self::Pairing => "Pair the gateway",
            Self::Done => "Ready",
        }
    }
    /// The first part `status` has not finished.
    fn of(status: Option<&BrokerStatus>) -> Self {
        match status {
            Some(s) if s.exists && s.unlocked && s.totp_enrolled == Some(true) => {
                if s.gateway_paired == Some(true) {
                    Self::Done
                } else {
                    Self::Pairing
                }
            }
            Some(s) if s.exists && s.unlocked => Self::Authenticator,
            _ => Self::Vault,
        }
    }
    /// How this part stands while `at` is the part on screen.
    fn state(self, at: Self) -> StepState {
        if (self as u8) < (at as u8) {
            StepState::Complete
        } else {
            StepState::Upcoming
        }
    }
}

/// Creating the vault, adding an authenticator and pairing the gateway, one
/// step at a time. The step shown is the first the broker reports unfinished,
/// so the dialog follows the vault however its state changes.
#[component]
fn VaultSetup(panel: Panel, forms: Forms, onclose: EventHandler<()>) -> Element {
    let at = SetupPart::of((panel.status)().as_ref());
    let flow = (panel.flow)();
    let busy = (panel.busy)();
    let availability = availability(panel);
    rsx! { Dialog { open: true, onclose: move |_| onclose.call(()), title: rsx! { "Set up the vault" }, size: DialogSize::Md, scrollable: true,
        description: rsx! { "The vault keeps API keys and other credentials encrypted on the gateway host." },
        footer: rsx! {
            if flow != Flow::Idle {
                FlowActions { panel, forms }
            } else {
                match at {
                    SetupPart::Vault => rsx! {
                        Button { variant: ButtonVariant::Ghost, availability: availability.clone(), onclick: move |_| onclose.call(()), "Cancel" }
                        OpenVault { panel, forms }
                    },
                    SetupPart::Authenticator => rsx! {
                        Button { variant: ButtonVariant::Ghost, availability: availability.clone(), onclick: move |_| onclose.call(()), "Not now" }
                        Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy, onclick: move |_| panel.start(Task::Enroll), "Set up two-factor" }
                    },
                    SetupPart::Pairing => rsx! {
                        Button { variant: ButtonVariant::Ghost, availability: availability.clone(), onclick: move |_| onclose.call(()), "Not now" }
                        Button { variant: ButtonVariant::Primary, availability: availability.clone(), busy, onclick: move |_| panel.start(Task::Pair), "Pair gateway" }
                    },
                    SetupPart::Done => rsx! {
                        Button { variant: ButtonVariant::Primary, onclick: move |_| onclose.call(()), "Done" }
                    },
                }
            }
        },
        Stack {
            Steps { label: name!("Vault setup steps"),
                for part in SetupPart::STEPS {
                    Step { key: "{part:?}", state: part.state(at), current: part == at, "{part.title()}" }
                }
            }
            PanelNotices { panel }
            if flow != Flow::Idle {
                FlowFields { panel, forms }
            } else {
                match at {
                    SetupPart::Vault => rsx! { FlowFields { panel, forms } },
                    SetupPart::Authenticator => rsx! {
                        p { "Add the vault to an authenticator app. Then unlocking it, and changes such as adding a key, also ask for the app's current code." }
                    },
                    SetupPart::Pairing => rsx! {
                        p { "Pairing lets the running gateway use credentials while the vault is unlocked. Start the gateway first if it is stopped. Restarting it requires pairing again." }
                    },
                    SetupPart::Done => rsx! {
                        Alert { tone: AlertTone::Success, title: rsx! { "Vault set up" }, "Encryption is active, an authenticator is enrolled, and the gateway holds a current pairing." }
                    },
                }
            }
        }
    } }
}

/// A flow that started from the card, such as confirming it is you before a
/// change, in its own dialog. It closes once the flow ends.
#[component]
fn FlowDialog(panel: Panel, forms: Forms, onclose: EventHandler<()>) -> Element {
    let flow = (panel.flow)();
    let title = match &flow {
        Flow::StepUp(_) => "Confirm it is you",
        Flow::UnlockCode => "Unlock the vault",
        Flow::Confirm => "Add an authenticator",
        Flow::RemoveTotp => "Remove two-factor",
        Flow::Idle => "Vault",
    };
    rsx! { Dialog { open: true, onclose: move |_| onclose.call(()), title: rsx! { "{title}" }, size: DialogSize::Md, scrollable: true,
        footer: rsx! { FlowActions { panel, forms } },
        Stack {
            PanelNotices { panel }
            FlowFields { panel, forms }
        }
    } }
}

/// Scoped to the removal confirmation so lock/disconnect unmounts its inputs.
#[component]
pub(super) fn TotpRemoval(
    availability: Availability,
    onremove: EventHandler<(WireSecret, WireSecret)>,
    onkeep: EventHandler<()>,
) -> Element {
    let mut password = use_signal(String::new);
    let mut code = use_signal(String::new);
    rsx! {
        Alert { tone: AlertTone::Warning, title: rsx! { "Remove two-factor authentication?" },
            "Future unlocks will require only the vault password. This does not change credential policies or approve agent use. Enter your password and an unused current code; a recent authentication does not replace either check."
        }
        Field { label: rsx! { "Vault password" },
            Input { r#type: InputType::Password, value: ReadSignal::from(password), availability: availability.clone(), oninput: move |v| password.set(v), autocomplete: "current-password" }
        }
        Field { label: rsx! { "Authenticator code" },
            Input { value: ReadSignal::from(code), availability: availability.clone(), oninput: move |v| code.set(v), autocomplete: "one-time-code", inputmode: "numeric" }
        }
        Button { variant: ButtonVariant::Primary, availability: availability.clone(),
            onclick: move |_| onremove.call((WireSecret::new(take(password)), WireSecret::new(take(code)))), "Remove two-factor" }
        Button { variant: ButtonVariant::Ghost, availability, onclick: move |_| { take(password); take(code); onkeep.call(()); }, "Keep two-factor" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step_up(task: Task) -> String {
        let mut dom =
            VirtualDom::new_with_props(|task: Task| rsx! { StepUpDetails { task } }, task);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn vault_setup_shows_the_first_step_the_broker_reports_unfinished() {
        let status = |exists, unlocked, totp, paired| BrokerStatus {
            exists,
            unlocked,
            totp_enrolled: totp,
            agent_access: None,
            step_up_active: false,
            gateway_paired: paired,
        };
        assert_eq!(SetupPart::of(None), SetupPart::Vault);
        assert_eq!(
            SetupPart::of(Some(&status(false, false, None, None))),
            SetupPart::Vault
        );
        // A locked vault is unlocked first: what is in it is unknown until then.
        assert_eq!(
            SetupPart::of(Some(&status(true, false, None, None))),
            SetupPart::Vault
        );
        assert_eq!(
            SetupPart::of(Some(&status(true, true, Some(false), Some(true)))),
            SetupPart::Authenticator
        );
        assert_eq!(
            SetupPart::of(Some(&status(true, true, Some(true), None))),
            SetupPart::Pairing
        );
        assert_eq!(
            SetupPart::of(Some(&status(true, true, Some(true), Some(true)))),
            SetupPart::Done
        );
        // The steps before the one shown are finished; at the end, all are.
        assert_eq!(
            SetupPart::Vault.state(SetupPart::Pairing),
            StepState::Complete
        );
        assert_eq!(
            SetupPart::Pairing.state(SetupPart::Pairing),
            StepState::Upcoming
        );
        assert!(
            SetupPart::STEPS
                .iter()
                .all(|part| part.state(SetupPart::Done) == StepState::Complete)
        );
    }

    #[test]
    fn a_step_up_names_the_change_it_confirms() {
        let name = uuid::Uuid::new_v4().to_string();
        let destination = format!("https://{}.example.invalid", uuid::Uuid::new_v4().simple());
        let html = step_up(Task::SetCredentialDestinations {
            name: name.clone(),
            destinations: vec![destination.clone()],
        });
        assert!(html.contains("permitted destinations"), "{html}");
        assert!(
            html.contains(&name) && html.contains(&destination),
            "{html}"
        );
        let html = step_up(Task::SetCredentialDestinations {
            name,
            destinations: vec![],
        });
        assert!(html.contains("brokered use will be refused"), "{html}");
        let html = step_up(Task::Pair);
        assert!(html.contains("pairing the gateway"), "{html}");
        assert!(!html.contains("<code"), "{html}");
    }
}
