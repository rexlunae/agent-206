//! The Get started checklist's steps, each from what the gateway, the vault
//! broker and the snapshot report now.
use super::VaultSeen;
use crate::route::Route;
use a206_core::{
    AgentProfiles, ErrorReport, GatewayPhase, GatewayReport, MessengerKind, MessengerState,
    SkillSummary, Snapshot,
};
use fc_dioxus::prelude::*;

pub(super) const VAULT: &str = "Create and unlock the vault";
pub(super) const TOTP: &str = "Enroll an authenticator";
pub(super) const PAIR: &str = "Pair the gateway with the vault";
pub(super) const CONVERSATION: &str = "Start a conversation";
pub(super) const PROFILES: &str = "Configure agent profiles";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Done,
    ToDo,
    /// Recommended, not required.
    Optional,
    /// Nobody has reported it, or it is set up somewhere else.
    Unknown,
    Checking,
    #[cfg(not(target_arch = "wasm32"))]
    Unavailable,
}
impl Progress {
    pub(super) fn badge(self) -> (&'static str, BadgeTone, IconName) {
        match self {
            Self::Done => ("Done", BadgeTone::Success, IconName::Check),
            Self::ToDo => ("To do", BadgeTone::Warning, IconName::ArrowEnd),
            Self::Optional => ("Recommended", BadgeTone::Info, IconName::ArrowEnd),
            Self::Unknown => ("Unknown", BadgeTone::Neutral, IconName::Info),
            Self::Checking => ("Checking", BadgeTone::Neutral, IconName::Clock),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Unavailable => ("Unavailable in TUI", BadgeTone::Warning, IconName::Info),
        }
    }
}

/// Where a setup step leads when not completed inline inside Get started.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    Page(Route),
    Settings(crate::overlays::SettingsSection),
}

impl Target {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Page(route) => route.label(),
            Self::Settings(section) => section.label(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Step {
    pub(super) title: &'static str,
    pub(super) detail: String,
    pub(super) progress: Progress,
    /// Where this step is done when it is not completed inline here.
    pub(super) page: Option<Target>,
}
impl Step {
    pub(super) fn new(title: &'static str, progress: Progress, detail: impl Into<String>) -> Self {
        Self {
            title,
            detail: detail.into(),
            progress,
            page: None,
        }
    }
    pub(super) fn on(mut self, page: Route) -> Self {
        self.page = Some(Target::Page(page));
        self
    }
    pub(super) fn on_settings(mut self, section: crate::overlays::SettingsSection) -> Self {
        self.page = Some(Target::Settings(section));
        self
    }
}

pub(super) fn gateway_step(gateway: Option<&GatewayReport>) -> Step {
    let step = match gateway {
        None => Step::new(
            "Choose and start a gateway",
            Progress::Checking,
            "Checking the configured gateway…",
        ),
        Some(report) => match report.phase {
            GatewayPhase::Running => Step::new(
                "Choose and start a gateway",
                Progress::Done,
                format!("Running: {}", report.target),
            ),
            GatewayPhase::Stopped => Step::new(
                "Choose and start a gateway",
                Progress::ToDo,
                format!(
                    "Stopped: {}. Start it from the Gateway page.",
                    report.target
                ),
            ),
            GatewayPhase::Offline => Step::new(
                "Choose and start a gateway",
                Progress::ToDo,
                format!(
                    "Not reachable: {}. The Gateway page shows why.",
                    report.target
                ),
            ),
        },
    };
    step.on_settings(crate::overlays::SettingsSection::Gateway)
}

pub(super) fn vault_steps(vault: Option<VaultSeen>, gateway: Option<&GatewayReport>) -> [Step; 3] {
    let unknown = |title, detail: &str| Step::new(title, Progress::Unknown, detail);
    match vault {
        None => [VAULT, TOTP, PAIR]
            .map(|title| Step::new(title, Progress::Checking, "Checking the vault…")),
        #[cfg(not(target_arch = "wasm32"))]
        Some(VaultSeen::Unavailable) => [VAULT, TOTP, PAIR].map(|title| {
            Step::new(title, Progress::Unavailable,
                "Vault controls cannot keep secrets private in the TUI. Use the desktop client or run `agent206 vault --help` in a trusted terminal on the gateway host.")
        }),
        Some(VaultSeen::Remote) => {
            let detail =
                "This gateway runs on another computer. Run `agent206 setup` in a terminal there.";
            [
                unknown(VAULT, detail),
                unknown(TOTP, detail),
                unknown(PAIR, detail),
            ]
        }
        Some(VaultSeen::Unreadable) => {
            let detail = "The vault state could not be read. The vault card below shows why.";
            [
                unknown(VAULT, detail),
                unknown(TOTP, detail),
                unknown(PAIR, detail),
            ]
        }
        Some(VaultSeen::Facts(facts)) => {
            let vault = match (facts.exists, facts.unlocked) {
                (false, _) => Step::new(
                    VAULT,
                    Progress::ToDo,
                    "Choose a password below. It encrypts every credential and cannot be recovered.",
                ),
                (true, false) => Step::new(
                    VAULT,
                    Progress::ToDo,
                    "The vault is locked. Unlock it below.",
                ),
                (true, true) => Step::new(VAULT, Progress::Done, "Created and unlocked."),
            };
            let totp = match facts.totp_enrolled {
                Some(true) => Step::new(TOTP, Progress::Done, "Two-factor authentication is on."),
                Some(false) => Step::new(
                    TOTP,
                    Progress::Optional,
                    "Adds a code from your authenticator app to unlocking and sensitive changes.",
                ),
                None if !facts.exists => Step::new(TOTP, Progress::ToDo, "Create the vault first."),
                None => unknown(TOTP, "Unknown while the vault is locked."),
            };
            // As in the doctor: the broker voids pairings on lock, so a token
            // the gateway still holds counts only while the broker also
            // reports a pairing for this unlock.
            let held = gateway
                .and_then(|report| report.info.as_ref())
                .and_then(|info| info.vault_paired);
            let running = gateway.is_some_and(|report| report.phase == GatewayPhase::Running);
            let pair = match (held, facts.paired) {
                _ if !facts.unlocked => Step::new(
                    PAIR,
                    Progress::ToDo,
                    "Unlock the vault first; locking it ends every pairing.",
                ),
                _ if !running => {
                    Step::new(PAIR, Progress::ToDo, "Start the gateway, then pair it.")
                }
                (Some(false), _) | (_, Some(false)) => Step::new(
                    PAIR,
                    Progress::ToDo,
                    "Not paired. Pair it from the desktop vault card, or run `agent206 setup`.",
                ),
                (Some(true), Some(true)) => Step::new(
                    PAIR,
                    Progress::Done,
                    "The gateway can make requests that use your credentials.",
                ),
                _ => unknown(
                    PAIR,
                    "The vault and the gateway have not both reported this pairing.",
                ),
            };
            [vault, totp, pair]
        }
    }
}

/// Done once an unexpired catalog lists a model, since a conversation can
/// only use one of those.
pub(super) fn provider_step(snapshot: &Snapshot, now: u64) -> Step {
    const TITLE: &str = "Connect a model provider";
    let connections = snapshot.settings.providers.len();
    let models = crate::catalogs::current_models(snapshot, now).count();
    let step = match (connections, models) {
        (0, _) => Step::new(
            TITLE,
            Progress::ToDo,
            "Add a hosted API or a local server. Models come from the provider's own catalog.",
        ),
        (_, 0) => Step::new(
            TITLE,
            Progress::ToDo,
            format!(
                "Connections: {connections}. No current catalog lists a model; refresh one on Connections."
            ),
        ),
        _ => Step::new(
            TITLE,
            Progress::Done,
            format!("Connections: {connections}. Models listed by their APIs: {models}."),
        ),
    };
    step.on_settings(crate::overlays::SettingsSection::Connections)
}

pub(super) fn conversation_step(snapshot: &Snapshot) -> Step {
    const TITLE: &str = CONVERSATION;
    match snapshot.threads.len() {
        0 => Step::new(
            TITLE,
            Progress::ToDo,
            "Start one below or from the workspace.",
        ),
        count => Step::new(TITLE, Progress::Done, format!("{count} so far.")),
    }
}

pub(super) fn agent_step(profiles: Option<&Result<AgentProfiles, ErrorReport>>) -> Step {
    const TITLE: &str = PROFILES;
    let step = match profiles {
        None => Step::new(TITLE, Progress::Checking, "Checking agent profiles…"),
        Some(Err(_)) => Step::new(
            TITLE,
            Progress::Unknown,
            "Agent profiles could not be read. Refresh or open Agents for details.",
        ),
        Some(Ok(list)) if !list.problems.is_empty() => Step::new(
            TITLE,
            Progress::ToDo,
            format!(
                "Usable delegated-agent profiles: {}. Profile files with errors: {}. Open Agents to fix them.",
                list.profiles.len(),
                list.problems.len()
            ),
        ),
        Some(Ok(list)) if !list.profiles.is_empty() => Step::new(
            TITLE,
            Progress::Done,
            format!("Usable delegated-agent profiles: {}.", list.profiles.len()),
        ),
        Some(Ok(_)) => Step::new(
            TITLE,
            Progress::Optional,
            "Create a reusable preset for delegated agents in Agents. Conversations can also run without one.",
        ),
    };
    step.on(Route::Prompts {})
}

pub(super) fn steps(
    gateway: Option<&GatewayReport>,
    vault: Option<VaultSeen>,
    snapshot: &Snapshot,
    now: u64,
    profiles: Option<&Result<AgentProfiles, ErrorReport>>,
) -> Vec<Step> {
    let mut steps = vec![gateway_step(gateway)];
    steps.extend(vault_steps(vault, gateway));
    steps.push(provider_step(snapshot, now));
    steps.push(agent_step(profiles));
    steps.push(conversation_step(snapshot));
    steps
}

/// Steps that widen what Agent 206 can reach. None is needed to start, so they
/// stay out of the checklist count.
/// `skills` is the gateway's last skill listing: `None` until it answers.
/// `running` is whether the gateway reports itself running now; otherwise the
/// snapshot's messenger states are from before it stopped.
pub(super) fn extras(
    snapshot: &Snapshot,
    running: bool,
    skills: Option<&Result<Vec<SkillSummary>, ErrorReport>>,
) -> [Step; 3] {
    let done_or = |done: bool, title, detail: String, hint: String| {
        if done {
            Step::new(title, Progress::Done, detail)
        } else {
            Step::new(title, Progress::Optional, hint)
        }
    };
    let projects = snapshot.projects.len();
    let messengers = &snapshot.settings.messengers;
    let enabled: Vec<_> = messengers.iter().filter(|m| m.enabled).collect();
    // What the gateway reports for a turned-on messenger; one it has not
    // reported yet has not started.
    let state = |name: &str| {
        snapshot
            .messengers
            .iter()
            .find(|status| status.name == name)
            .map_or(MessengerState::Stopped, |status| status.state)
    };
    let connected = enabled
        .iter()
        .filter(|m| state(&m.name) == MessengerState::Connected)
        .count();
    const MESSENGER: &str = "Connect a messenger";
    let messenger = if !running && !enabled.is_empty() {
        Step::new(
            MESSENGER,
            Progress::Unknown,
            "The gateway is not running, so whether a messenger is connected is unknown.",
        )
    } else {
        done_or(
            connected > 0,
            MESSENGER,
            format!("Connected: {connected} of {}.", messengers.len()),
            if messengers.is_empty() {
                let kinds: Vec<_> = MessengerKind::ALL.iter().map(|kind| kind.label()).collect();
                let kinds = match kinds.split_last() {
                    Some((last, rest)) if !rest.is_empty() => {
                        format!("{} or {last}", rest.join(", "))
                    }
                    _ => kinds.concat(),
                };
                format!(
                    "Reach your agent from {kinds}. Any token it signs in with stays in the vault."
                )
            } else if enabled.is_empty() {
                "Configured but turned off; a messenger connects only once you turn it on.".into()
            } else {
                let states: Vec<_> = enabled
                    .iter()
                    .map(|m| format!("{}: {}", m.name, state(&m.name).label()))
                    .collect();
                format!(
                    "Turned on but not connected ({}). The Messengers page shows why.",
                    states.join(", ")
                )
            },
        )
    };
    [
        done_or(
            projects > 0,
            "Add a project",
            format!("Projects: {projects}."),
            "Point a project at a folder so its conversations share a root and a coordinator."
                .into(),
        )
        .on(Route::Projects {}),
        messenger.on_settings(crate::overlays::SettingsSection::Messengers),
        skill_step(skills, done_or).on(Route::Extensions {}),
    ]
}

/// Counts what the gateway offers now: an approval whose `SKILL.md` changed
/// since, or that no longer exists, is not an enabled skill.
pub(super) fn skill_step(
    skills: Option<&Result<Vec<SkillSummary>, ErrorReport>>,
    done_or: impl Fn(bool, &'static str, String, String) -> Step,
) -> Step {
    const TITLE: &str = "Enable a skill";
    match skills {
        None => Step::new(TITLE, Progress::Checking, "Reading the gateway's skills…"),
        Some(Err(_)) => Step::new(
            TITLE,
            Progress::Unknown,
            "The gateway's skills could not be read; the error is shown below.",
        ),
        Some(Ok(list)) => {
            let enabled = list.iter().filter(|skill| skill.enabled).count();
            let changed = list.iter().filter(|skill| skill.changed).count();
            let hint = if changed > 0 {
                format!(
                    "Changed since you approved them: {changed}. Review them again to turn them back on."
                )
            } else {
                "Review a skill folder from your profile and turn it on. Skills never add permissions."
                    .into()
            };
            done_or(enabled > 0, TITLE, format!("Enabled: {enabled}."), hint)
        }
    }
}

/// Whether setup should open by itself: a gateway with no model provider
/// has nothing to run a conversation with yet.
pub(crate) fn needs_setup(snapshot: &Snapshot) -> bool {
    snapshot.settings.providers.is_empty()
}

/// Whether the workspace should point at this page: the steps the snapshot
/// alone can tell are unfinished.
pub(crate) fn unfinished(snapshot: &Snapshot, now: u64) -> bool {
    provider_step(snapshot, now).progress != Progress::Done || snapshot.threads.is_empty()
}
