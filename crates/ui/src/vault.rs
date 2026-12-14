//! Vault setup on the Security page of the desktop and web clients:
//! create, unlock and lock the vault, pair the local gateway and enroll an
//! authenticator. Every request goes to the separate vault broker, which
//! enforces its own throttling and step-up rules; this panel holds no policy.
//!
//! Passwords and codes live only in their input's value until submitted and
//! are cleared on submit. A password kept for the authenticator-code retry is
//! held as a zeroizing [`WireSecret`], never rendered. The enrollment key is
//! shown as text content so it can be copied into an authenticator app.
//! Terminal clients do not mount the panel: the pinned terminal renderer does
//! not provide safe password input (dioxus-tui#6).
#[cfg(not(target_arch = "wasm32"))]
use crate::error::ErrorNotice;
#[cfg(any(test, target_arch = "wasm32"))]
use crate::vault_backend::Session;
use crate::vault_backend::unexpected;
use a206_core::ErrorReport;
#[cfg(not(target_arch = "wasm32"))]
use a206_core::GatewayTarget;
use a206_vault_channel::{
    Code as BrokerError, Failure as VaultError, Reply, Request, Secret as WireSecret,
    Status as BrokerStatus,
};
use fc_dioxus::prelude::*;
mod agent_access;
mod agent_lists;
mod credential_policy;
mod credentials;
mod migration;
mod pairing_dialog;
mod panel;
mod view;
#[cfg(test)]
use agent_access::AgentAccessControl;
pub(crate) use pairing_dialog::VaultPairingDialog;
#[cfg(test)]
use panel::keep_both;
use panel::{Panel, broker_refused, failure};

/// Each submit takes the typed secret out of its field before anything else.
fn take(mut field: Signal<String>) -> String {
    std::mem::take(&mut *field.write())
}
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(test)]
use view::TotpRemoval;
use view::VaultPanel;

/// Provider setup supplies only non-secret details to the private vault panel.
#[derive(Clone, PartialEq)]
pub(crate) struct ProviderKey {
    pub(crate) label: String,
    pub(crate) origin: String,
}

/// The account name shown in the authenticator app, as the CLI uses by default.
const TOTP_ACCOUNT: &str = "agent206";

/// Where this client's vault controls apply.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, PartialEq)]
pub(crate) enum Placement {
    /// This computer's profile: its broker serves the local gateway.
    Local(PathBuf),
    /// The gateway runs elsewhere, with its own vault broker.
    Remote(String),
    /// The saved gateway setup could not be read.
    Unreadable(ErrorReport),
    /// The client was started without a profile.
    NoProfile,
    /// A sealed environment's window: its credentials are in its own vault,
    /// reached through the main profile at this directory.
    Environment(PathBuf),
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn placement() -> Placement {
    // Never the main vault's controls inside an environment (ENV-012).
    #[cfg(unix)]
    if let Some(window) = crate::environment::window() {
        return Placement::Environment(window.main_root().to_path_buf());
    }
    let Some((root, remote)) = crate::PROFILE.lock().ok().and_then(|p| p.clone()) else {
        return Placement::NoProfile;
    };
    // The gateway this client talks to now, which may be another of the
    // profile's than the one it started with.
    let active = crate::TARGET
        .lock()
        .ok()
        .and_then(|active| active.clone())
        .map(|(target, _)| target);
    let target = match active {
        Some(target) => Ok(Some(target)),
        None => a206_runtime::connection::resolve(&root, remote),
    };
    match target {
        Ok(Some(GatewayTarget::Ssh { endpoint })) => Placement::Remote(endpoint),
        // Without a chosen gateway, setup is shown instead of this page; a
        // local vault is still this profile's vault.
        Ok(Some(GatewayTarget::Local) | None) => Placement::Local(root),
        Err(error) => Placement::Unreadable(a206_runtime::error::report(&error)),
    }
}

/// `text` as one POSIX shell word.
#[cfg(not(target_arch = "wasm32"))]
fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The vault actions the broker's state makes possible.
#[derive(Debug, Default, PartialEq, Eq)]
struct Offer {
    create: bool,
    unlock: bool,
    lock: bool,
    pair: bool,
    enroll: bool,
    remove_totp: bool,
}
fn offer(status: &BrokerStatus, local: bool) -> Offer {
    Offer {
        create: !status.exists,
        unlock: status.exists && !status.unlocked,
        lock: status.unlocked,
        pair: status.unlocked,
        // Enrollment is known only once unlocked: it lives inside the vault.
        enroll: status.unlocked && status.totp_enrolled == Some(false),
        remove_totp: local && status.unlocked && status.totp_enrolled == Some(true),
    }
}
fn known(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "Yes",
        Some(false) => "No",
        None => "Unknown while locked",
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Task {
    Pair,
    Enroll,
    AddCredential,
    DeleteCredential {
        name: String,
    },
    SetAgentAccess(bool),
    SetCredentialDisabled {
        name: String,
        disabled: bool,
    },
    SetCredentialDestinations {
        name: String,
        destinations: Vec<String>,
    },
    SetCredentialPolicy {
        name: String,
        policy: a206_vault_channel::AccessPolicy,
    },
    /// Replace a credential's agent access list (AUTH-096).
    SetAgentList {
        name: String,
        incarnation: Option<String>,
        expected: a206_vault_channel::AgentList,
        agents: a206_vault_channel::AgentList,
    },
}
#[derive(Clone, PartialEq, Eq, Debug)]
enum Flow {
    Idle,
    /// The vault asked for an authenticator code; the password is held.
    UnlockCode,
    /// The task needs fresh authentication on this connection first.
    StepUp(Task),
    /// An enrollment was started; the app's first code confirms it.
    Confirm,
    /// Removal always requires both password and a fresh authenticator code.
    RemoveTotp,
}
struct Enrollment {
    otpauth_url: WireSecret,
    manual_key: WireSecret,
    graphic: Result<crate::totp_enrollment::Graphic, ErrorReport>,
}

/// A failure to show, with a title naming what went wrong for the user.
#[derive(Clone, Debug, PartialEq)]
struct Failure {
    title: String,
    report: ErrorReport,
}

/// The Security page's vault section for this client.
#[cfg(not(target_arch = "wasm32"))]
#[component]
pub(crate) fn VaultSection(
    #[props(default)] provider: Option<ProviderKey>,
    #[props(default)] onsaved: Option<EventHandler<String>>,
    #[props(default)] flows_in_dialog: bool,
) -> Element {
    rsx! { VaultPlacement { placement: placement(), terminal: crate::terminal_mode(), provider, onsaved, flows_in_dialog } }
}
#[cfg(not(target_arch = "wasm32"))]
#[component]
fn VaultPlacement(
    placement: Placement,
    #[props(default)] terminal: bool,
    #[props(default)] provider: Option<ProviderKey>,
    #[props(default)] onsaved: Option<EventHandler<String>>,
    #[props(default)] flows_in_dialog: bool,
) -> Element {
    // Refuse before mounting VaultPanel, including its broker session and all
    // password, authenticator, import and credential-entry state. Masking the
    // painted text alone would not fix the renderer's value-attribute handling.
    if terminal {
        return rsx! {
            Card { variant: CardVariant::Subtle,
                CardHeader { CardTitle { "Vault" } Badge { tone: BadgeTone::Warning, "Unavailable in TUI" } }
                CardBody {
                    p { "Vault controls are unavailable in the TUI because its input controls cannot keep passwords and API keys private." }
                    p { "Use the desktop client, or run `agent206 vault --help` for vault commands in a trusted terminal on the gateway host." }
                }
            }
        };
    }
    match placement {
        Placement::Local(root) => {
            rsx! { VaultPanel { target: root, allow_totp_removal: true, provider, onsaved, flows_in_dialog } }
        }
        Placement::Remote(endpoint) => rsx! {
            Card { variant: CardVariant::Subtle,
                CardHeader { CardTitle { "Vault" } Badge { tone: BadgeTone::Neutral, "Remote gateway" } }
                CardBody {
                    p { "This client uses the gateway at {endpoint}. Its vault broker runs on that host, and vault controls for a remote gateway are not available here yet." }
                    Text { tone: TextTone::Muted, "Run `agent206 vault init`, `agent206 vault unlock` and `agent206 vault totp enroll` in a terminal on that host." }
                }
            }
        },
        Placement::Unreadable(report) => rsx! {
            ErrorNotice { report, title: "Vault controls need a readable gateway setup".to_string() }
        },
        Placement::NoProfile => rsx! {
            Alert { title: rsx! { "Vault controls unavailable" }, "This client was started without a profile." }
        },
        Placement::Environment(main_root) => {
            let command = format!(
                "agent206 --data-dir {} vault --environment NAME add CREDENTIAL",
                shell_quoted(&main_root.display().to_string())
            );
            rsx! {
                Alert { title: rsx! { "This environment keeps its own credentials" },
                    p { "This window cannot add them yet. In a terminal, run this with the environment's name; it asks for a step-up on your main vault:" }
                    code { "{command}" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_directories_are_quoted_as_one_shell_word() {
        assert_eq!(shell_quoted("/home/sam/profile"), "'/home/sam/profile'");
        assert_eq!(shell_quoted("/tmp/it's"), "'/tmp/it'\\''s'");
    }

    #[test]
    fn forgetting_credentials_cancels_deletion_authentication() {
        let mut dom = VirtualDom::new(|| rsx! { div {} });
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let mut panel = Panel {
                allow_totp_removal: true,
                session: Signal::new(Session::open(std::env::temp_dir())),
                status: Signal::new(None),
                failure: Signal::new(None),
                warning: Signal::new(None),
                poll_failure: Signal::new(None),
                notice: Signal::new(None),
                busy: Signal::new(false),
                interactive_busy: Signal::new(false),
                flow: Signal::new(Flow::Idle),
                held: Signal::new(None),
                enrollment: Signal::new(None),
                import_review: Signal::new(None),
                import_totp: Signal::new(false),
                import_result: Signal::new(None),
                credential_page: Signal::new(None),
                credential_failure: Signal::new(None),
                credential_read_failure: Signal::new(None),
                key_editor: Signal::new(false),
                destination_editor: Signal::new(None),
                policy_editor: Signal::new(None),
                agent_list: Signal::new(None),
                delete_credential: Signal::new(None),
                progress: None,
            };
            let name = uuid::Uuid::new_v4().to_string();
            let pending = Flow::StepUp(Task::DeleteCredential { name: name.clone() });
            panel.flow.set(pending.clone());
            panel.delete_credential.set(Some(name.clone()));
            panel.show(status(true, true, Some(false)));
            assert_eq!((panel.flow)(), pending);
            assert_eq!((panel.delete_credential)(), Some(name.clone()));
            panel.cancel();
            assert_eq!((panel.flow)(), Flow::Idle);
            assert_eq!((panel.delete_credential)(), Some(name.clone()));
            panel.flow.set(pending.clone());
            panel.show(status(true, false, None));
            assert_eq!((panel.flow)(), Flow::Idle);
            assert_eq!((panel.delete_credential)(), None);
            assert!(offer(panel.status.peek().as_ref().unwrap(), true).unlock);
            // The unreadable/disconnected path forgets through the same method.
            panel.flow.set(pending);
            panel.delete_credential.set(Some(name));
            panel.forget_credentials();
            assert_eq!((panel.flow)(), Flow::Idle);
            assert_eq!((panel.delete_credential)(), None);
        });
    }

    #[test]
    fn access_controls_offer_the_opposite_known_state_and_hide_unknown() {
        fn root(enabled: Option<bool>) -> Element {
            rsx! { AgentAccessControl { enabled, availability: Availability::Enabled, onrequest: move |_| {} } }
        }
        for (state, action, absent) in [
            (
                Some(false),
                "Enable agent credential access",
                "Disable agent credential access",
            ),
            (
                Some(true),
                "Disable agent credential access",
                "Enable agent credential access",
            ),
        ] {
            let mut dom = VirtualDom::new_with_props(root, state);
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains(action), "{html}");
            assert!(!html.contains(absent), "{html}");
            assert!(html.contains("does not approve an operation"), "{html}");
        }
        let mut dom = VirtualDom::new_with_props(root, None);
        dom.rebuild_in_place();
        assert!(!dioxus_ssr::render(&dom).contains("<button"));
    }

    fn status(exists: bool, unlocked: bool, totp: Option<bool>) -> BrokerStatus {
        BrokerStatus {
            exists,
            unlocked,
            totp_enrolled: totp,
            agent_access: unlocked.then_some(false),
            step_up_active: false,
            gateway_paired: unlocked.then_some(false),
        }
    }

    #[test]
    fn a_status_failure_never_hides_the_action_failure() {
        let shown = |title: &str| Failure {
            title: title.to_owned(),
            report: unexpected().report,
        };
        let (mut primary, mut secondary) = (Some(shown("action")), None);
        keep_both(&mut primary, &mut secondary, shown("status"));
        assert_eq!(primary, Some(shown("action")));
        assert_eq!(secondary, Some(shown("status")));
        let (mut primary, mut secondary) = (None, None);
        keep_both(&mut primary, &mut secondary, shown("status"));
        assert_eq!(primary, Some(shown("status")));
        assert_eq!(secondary, None);
    }

    #[test]
    fn offers_only_what_the_vault_state_allows() {
        assert_eq!(
            offer(&status(false, false, None), true),
            Offer {
                create: true,
                ..Offer::default()
            }
        );
        assert_eq!(
            offer(&status(true, false, None), true),
            Offer {
                unlock: true,
                ..Offer::default()
            }
        );
        let unlocked = Offer {
            lock: true,
            pair: true,
            ..Offer::default()
        };
        assert_eq!(
            offer(&status(true, true, Some(false)), true),
            Offer {
                enroll: true,
                ..unlocked
            }
        );
        // Enrolled vaults offer no second enrollment.
        assert_eq!(
            offer(&status(true, true, Some(true)), true),
            Offer {
                lock: true,
                pair: true,
                remove_totp: true,
                ..Offer::default()
            }
        );
        assert!(!offer(&status(true, true, None), true).remove_totp);
        assert!(!offer(&status(true, false, Some(true)), true).remove_totp);
        // Network or unconfirmed web context must not offer removal, without
        // hiding the unrelated lock/pair controls.
        assert_eq!(offer(&status(true, true, Some(true)), false), unlocked);
    }

    #[test]
    fn authenticator_removal_requires_both_inputs_and_disables_them_during_submit() {
        fn root(availability: Availability) -> Element {
            rsx! { TotpRemoval { availability, onremove: |_| {}, onkeep: |_| {} } }
        }
        for (availability, disabled) in [
            (Availability::Enabled, false),
            (Availability::Disabled, true),
        ] {
            let mut dom = VirtualDom::new_with_props(root, availability);
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains("type=\"password\""), "{html}");
            assert!(
                html.contains("current-password") && html.contains("one-time-code"),
                "{html}"
            );
            assert!(html.contains("Keep two-factor"), "{html}");
            assert_eq!(
                html.matches("disabled=true").count(),
                if disabled { 4 } else { 0 },
                "{html}"
            );
        }
    }

    #[test]
    fn remote_gateway_shows_a_notice_without_controls() {
        fn root(endpoint: String) -> Element {
            rsx! { VaultPlacement { placement: Placement::Remote(endpoint) } }
        }
        let endpoint = format!("ssh://{}@example.invalid", uuid::Uuid::new_v4().simple());
        let mut dom = VirtualDom::new_with_props(root, endpoint.clone());
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains(&endpoint), "{html}");
        assert!(html.contains("not available here yet"), "{html}");
        assert!(!html.contains("<button"), "{html}");
        assert!(!html.contains("<input"), "{html}");
    }

    #[test]
    fn terminal_never_mounts_vault_inputs_or_actions() {
        fn root(placement: Placement) -> Element {
            rsx! { VaultPlacement { placement, terminal: true } }
        }
        // A local target must be refused before a broker session is opened;
        // remote and missing-profile states must not expose forms either.
        for placement in [
            Placement::Local(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string())),
            Placement::Remote(format!("ssh://{}@example.invalid", uuid::Uuid::new_v4())),
            Placement::NoProfile,
        ] {
            let mut dom = VirtualDom::new_with_props(root, placement);
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains("Unavailable in TUI"), "{html}");
            assert!(html.contains("agent206 vault --help"), "{html}");
            assert!(!html.contains("<input"), "{html}");
            assert!(!html.contains("<button"), "{html}");
            assert!(!html.contains("<form"), "{html}");
        }
    }
}

/// A public key entered from the gateway's trusted terminal authenticates the
/// broker independently of the HTTP relay. Never trust an API-returned key alone.
#[cfg(target_arch = "wasm32")]
#[component]
pub(crate) fn VaultSection(
    #[props(default)] provider: Option<ProviderKey>,
    #[props(default)] onsaved: Option<EventHandler<String>>,
    #[props(default)] flows_in_dialog: bool,
) -> Element {
    let mut verified = use_signal(|| None::<Vec<u8>>);
    let mut key = use_signal(String::new);
    let mut problem = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    if let Some(target) = verified() {
        return rsx! {
            Alert { tone: AlertTone::Success, title: rsx! { "Encrypted vault connection" },
                "The broker key is verified for this panel. Passwords and authenticator setup travel encrypted directly to the vault broker."
            }
            VaultPanel { target, allow_totp_removal: crate::sign_in::confirmed_loopback(), provider, onsaved, flows_in_dialog }
            Button { variant: ButtonVariant::Ghost, onclick: move |_| verified.set(None), "Disconnect vault controls" }
        };
    }
    rsx! {
        // Public status/lock remains available before the independent key
        // verification. No password or authenticator seed uses that API.
        crate::web_vault::WebVault {}
        Card { variant: CardVariant::Feature,
            CardHeader { CardTitle { "Connect securely to your vault" } Badge { tone: BadgeTone::Warning, "Verification required" } }
            CardBody {
                p { "Before entering a password, verify the vault broker using a trusted terminal on the computer running your gateway." }
                p { "Run this command with the same data directory used by the web server:" }
                code { "agent206 --data-dir <profile-directory> vault channel-key" }
                Field { label: rsx! { "Broker public key" }, hint: rsx! { "Paste the 64 hexadecimal characters printed in that terminal. This public key is safe to copy; never paste a password here." },
                    Input { value: ReadSignal::from(key), oninput: move |value: String| { key.set(value); problem.set(None); }, autocomplete: "off" }
                }
                if let Some(message) = problem() { Alert { tone: AlertTone::Danger, "{message}" } }
            }
            CardFooter {
                Button { variant: ButtonVariant::Primary, busy: busy(), availability: Availability::enabled_when(!busy()),
                    onclick: move |_| {
                        let value = key().trim().to_owned();
                        let parsed = parse_public_key(&value);
                        let Some(public) = parsed else { problem.set(Some("Enter the complete 64-character hexadecimal public key.".into())); return; };
                        busy.set(true);
                        spawn(async move {
                            // Verify possession before displaying secret-bearing inputs.
                            let session = Session::open(public.clone());
                            match session.status().await {
                                Ok(_) => { key.set(String::new()); verified.set(Some(public)); }
                                Err(error) => problem.set(Some(error.report.detail())),
                            }
                            busy.set(false);
                        });
                    }, "Verify and open vault setup" }
            }
        }
    }
}
#[cfg(any(target_arch = "wasm32", test))]
fn parse_public_key(value: &str) -> Option<Vec<u8>> {
    if value.len() != 64 || !value.is_ascii() {
        return None;
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod key_tests {
    use super::parse_public_key;
    #[test]
    fn public_keys_are_exactly_32_bytes_and_never_accept_secret_like_input() {
        assert_eq!(parse_public_key(&"a1".repeat(32)), Some(vec![0xa1; 32]));
        for invalid in [
            "a1".repeat(31),
            "a1".repeat(33),
            "x1".repeat(32),
            "é".repeat(32),
            "password".into(),
        ] {
            assert!(parse_public_key(&invalid).is_none());
        }
    }
}
