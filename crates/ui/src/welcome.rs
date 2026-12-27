//! The Get started page: one checklist of first-run setup, with the vault
//! controls beside it. Every step shows what the gateway, the vault broker
//! and the snapshot report right now; nothing is remembered as "done" by the
//! page itself, and a fact nobody reported stays unknown. The steps are the
//! ones `agent206 setup` walks through, plus a provider, agent profiles and a
//! first conversation; projects, messengers and skills follow as extras.
use crate::{State, call, dispatch, error::ErrorNotice, route::Route};
use a206_core::{
    AgentProfiles, Command, ErrorKind, ErrorReport, GatewayPhase, Mode, Reply, SkillSummary,
};
use fc_dioxus::prelude::*;

/// What a vault card last read from its broker, in terms the checklist uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VaultFacts {
    pub(crate) exists: bool,
    pub(crate) unlocked: bool,
    /// Unknown while locked: enrollment lives inside the vault.
    pub(crate) totp_enrolled: Option<bool>,
    /// Whether the gateway holds a pairing for this unlock, when the broker says.
    pub(crate) paired: Option<bool>,
}

/// The vault card's latest reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VaultSeen {
    Facts(VaultFacts),
    /// The vault belongs to a remote gateway and is set up on that host.
    Remote,
    /// The state could not be read; the vault card shows why.
    Unreadable,
    /// This renderer cannot safely accept vault secrets.
    #[cfg(not(target_arch = "wasm32"))]
    Unavailable,
}

/// Provided by the Get started page so the vault card it embeds can report
/// what it reads. Elsewhere the card finds no listener and reports nothing.
#[derive(Clone, Copy)]
pub(crate) struct VaultProgress(Signal<Option<VaultSeen>>);
impl VaultProgress {
    /// The page's listener, when the calling component is on it. A hook:
    /// call it in the component body, not in a spawned task.
    pub(crate) fn listener() -> Option<Self> {
        try_use_context::<Self>()
    }
    pub(crate) fn report(mut self, seen: VaultSeen) {
        self.0.set(Some(seen));
    }
}

/// How often a vault card on the Get started page re-reads its broker, so
/// a lock or unlock from another client or the CLI reaches the checklist.
pub(crate) const VAULT_POLL: std::time::Duration = std::time::Duration::from_secs(5);

mod steps;
use steps::{Progress, Step, extras, steps};
#[cfg(test)]
use steps::{agent_step, provider_step, vault_steps};
pub(crate) use steps::{needs_setup, unfinished};

/// The profile's skills as the gateway last listed them, and a way to list
/// them again; `None` while a listing is pending.
#[derive(Clone, Copy)]
struct SkillListing {
    skills: Signal<Option<Result<Vec<SkillSummary>, ErrorReport>>>,
    /// Each read is numbered; only the latest may report, so a slow reply
    /// from before an approval or a gateway switch never overwrites a newer one.
    latest: Signal<u64>,
}
impl SkillListing {
    fn reload(mut self) {
        let request = self.latest.peek().wrapping_add(1);
        self.latest.set(request);
        self.skills.set(None);
        // Detached: the reply lands in this page's signals, and one that
        // outlives the page or a newer read is dropped by the check below.
        spawn(async move {
            let read = match call(Command::Skills).await {
                Ok(Reply::Skills(list)) => Ok(list),
                Ok(_) => Err(ErrorReport::new(
                    ErrorKind::Protocol,
                    "The gateway answered the skill listing with a different reply",
                )),
                Err(report) => {
                    crate::error::record("skills", &report);
                    Err(report)
                }
            };
            if *self.latest.peek() == request {
                self.skills.set(Some(read));
            }
        });
    }
}
/// Lists the skills now and again whenever approvals made elsewhere arrive
/// as settings revisions or another gateway is chosen; edits to a skill's
/// files change neither, so the page also offers a refresh.
fn use_skill_listing(state: State) -> SkillListing {
    let listing = SkillListing {
        skills: use_signal(|| None),
        latest: use_signal(|| 0),
    };
    let revision = state.data.read().settings.revision;
    let gateway_generation = (state.gateway_generation)();
    use_effect(use_reactive!(|revision, gateway_generation| {
        let _ = (revision, gateway_generation);
        listing.reload();
    }));
    listing
}

#[derive(Clone, Copy)]
struct ProfileListing {
    profiles: Signal<Option<Result<AgentProfiles, ErrorReport>>>,
    latest: Signal<u64>,
}
impl ProfileListing {
    fn reload(mut self) {
        let request = self.latest.peek().wrapping_add(1);
        self.latest.set(request);
        self.profiles.set(None);
        spawn(async move {
            let result = crate::agent_files::load_profiles().await;
            if let Err(report) = &result {
                crate::error::record("agent_profiles", report);
            }
            if *self.latest.peek() == request {
                self.profiles.set(Some(result));
            }
        });
    }
}

fn use_profile_listing(state: State) -> ProfileListing {
    let listing = ProfileListing {
        profiles: use_signal(|| None),
        latest: use_signal(|| 0),
    };
    let gateway_generation = (state.gateway_generation)();
    use_effect(use_reactive!(|gateway_generation| {
        let _ = gateway_generation;
        listing.reload();
    }));
    listing
}

/// The old address of Get started: the setup dialog over the workspace.
#[component]
pub(crate) fn Welcome() -> Element {
    rsx! { crate::tasks::OpenOver { task: crate::tasks::Task::GetStarted, over: Route::Workspace {} } }
}

/// First-run setup, one step at a time, in a dialog. It opens by itself once
/// a gateway answers with nothing set up, and from the workspace's banner,
/// General settings and the command palette.
#[component]
pub(crate) fn GetStartedDialog(onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let tasks = crate::tasks::Tasks::listener();
    let progress = use_context_provider(|| VaultProgress(Signal::new(None)));
    let now = crate::catalogs::use_catalog_clock(state)();
    let listing = use_skill_listing(state);
    let profiles = use_profile_listing(state);
    let vault = initial_vault(progress);
    let snapshot = state.data.read();
    let gateway = state.gateway.read();
    let profile_result = (profiles.profiles)();
    let steps = steps(
        gateway.as_ref(),
        vault,
        &snapshot,
        now,
        profile_result.as_ref(),
    );
    let gateway_running = gateway
        .as_ref()
        .is_some_and(|report| report.phase == GatewayPhase::Running);
    let skills = (listing.skills)();
    let extras = extras(&snapshot, gateway_running, skills.as_ref());
    let skills_failed = skills.and_then(Result::err);
    // The step on screen: the one chosen, or else the first not yet done, so the flow
    // moves on by itself as the gateway and vault report progress.
    let mut chosen = use_signal(|| None::<usize>);
    let first_open = steps
        .iter()
        .position(|step| step.progress != Progress::Done)
        .unwrap_or(0);
    let shown = chosen()
        .filter(|&index| index < steps.len())
        .unwrap_or(first_open);
    let no_conversations = snapshot.threads.is_empty();
    let all_done = steps.iter().all(|step| step.progress == Progress::Done);
    let navigator = use_navigator();
    let follow = use_callback(move |target: steps::Target| match target {
        steps::Target::Page(page) => {
            onclose.call(());
            navigator.push(page);
        }
        steps::Target::Settings(section) => {
            if let Some(overlays) = try_consume_context::<crate::overlays::Overlays>() {
                overlays.open_settings(section);
            } else {
                onclose.call(());
            }
        }
    });
    rsx! { Dialog { open: true, onclose, title: rsx! { "Get started" }, size: DialogSize::Lg, scrollable: true,
        description: rsx! { "Set up Agent 206 one step at a time. Each step shows what your gateway and vault report now, so you can also do them in any order." },
        footer: rsx! { Button { variant: if all_done { ButtonVariant::Primary } else { ButtonVariant::Ghost }, onclick: move |_| onclose.call(()), if all_done { "Done" } else { "Not now" } } },
        Stack {
        SetupFlow { steps, shown, onchoose: move |index| chosen.set(Some(index)), no_conversations,
            onrecheck: move |()| profiles.reload(), onfollow: follow, onclose }
        if let Some(Err(report)) = profile_result {
            ErrorNotice { report, title: "Agent profiles could not be read".to_owned() }
        } else if let Some(Ok(list)) = profile_result {
            ProfileProblems { problems: list.problems }
        }
        Disclosure { summary: rsx! { "When you're ready" }, hint: rsx! { "Projects, messengers and skills" },
            Stack {
                List { divided: true,
                    for step in extras { StepItem { key: "{step.title}", step, onfollow: follow } }
                }
                if let Some(report) = skills_failed { ErrorNotice { report, title: "Skills could not be read".to_owned() } }
                Cluster { Button { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, onclick: move |_| listing.reload(), "Check skills again" } }
            }
        }
        Disclosure { summary: rsx! { "Other ways to set up" }, hint: rsx! { "Import, or the terminal" },
            Stack {
                p { "Review a RustyClaw installation and select connections or disabled messengers to add. Credentials and tool permissions stay unchanged." }
                Cluster { Button { variant: ButtonVariant::Secondary, aria_haspopup: "dialog",
                    onclick: move |_| crate::tasks::open(tasks, crate::tasks::Task::Import), "Import settings…" } }
                Text { tone: TextTone::Muted, "Working in a terminal? `agent206 setup` runs the gateway, vault, authenticator and pairing steps through the same requests, then prints the health report." }
            }
        }
    } } }
}

/// The titles of the steps done with the vault card.
const VAULT_STEPS: [&str; 3] = [steps::VAULT, steps::TOTP, steps::PAIR];

#[component]
fn ProfileProblems(problems: Vec<a206_core::ProfileProblem>) -> Element {
    rsx! {
        for problem in problems {
            ErrorNotice { key: "{problem.file}", report: problem.error, title: format!("{} cannot be used", problem.file) }
        }
    }
}

/// The first-run steps in order beside the one on screen, with how many are done.
#[component]
fn SetupFlow(
    steps: Vec<Step>,
    shown: usize,
    onchoose: EventHandler<usize>,
    no_conversations: bool,
    onrecheck: EventHandler<()>,
    /// Go to a page or settings section: setup closes first.
    onfollow: EventHandler<steps::Target>,
    onclose: EventHandler<()>,
) -> Element {
    let state = use_context::<State>();
    let done = steps
        .iter()
        .filter(|step| step.progress == Progress::Done)
        .count();
    let total = steps.len();
    let current = steps.get(shown).cloned();
    let on_vault = current
        .as_ref()
        .is_some_and(|step| VAULT_STEPS.contains(&step.title));
    rsx! { Stack {
        Cluster { Badge { tone: if done == total { BadgeTone::Success } else { BadgeTone::Accent }, "{done} of {total} done" } }
        Sidebar {
            Steps { label: name!("Setup steps"), vertical: true,
                for (index, step) in steps.iter().enumerate() {
                    SetupStep { key: "{step.title}", step: step.clone(), index, current: index == shown, onchoose }
                }
            }
            SidebarMain {
                Stack {
                    if let Some(step) = current {
                        {
                            let (label, tone, icon) = step.progress.badge();
                            rsx! { Cluster {
                                Text { tag: HtmlTag::H3, type_role: TypeRole::Title, "Step {shown + 1} of {total}: {step.title}" }
                                Badge { tone, Icon { name: icon, size: IconSize::Sm } "{label}" }
                            } }
                        }
                        p { "{step.detail}" }
                        Cluster {
                            if let Some(page) = step.page {
                                Button { variant: ButtonVariant::Primary, onclick: {
                                        let page = page.clone();
                                        move |_| onfollow.call(page.clone())
                                    }, "Open {page.label()}" }
                            }
                            if step.title == steps::CONVERSATION && no_conversations {
                                Button { variant: ButtonVariant::Primary,
                                    onclick: move |_| {
                                        dispatch(state, Command::CreateThread { title: "New conversation".into(), mode: Mode::Chat });
                                        onclose.call(());
                                    },
                                    "Start a conversation" }
                            }
                            if step.title == steps::PROFILES {
                                Button { variant: ButtonVariant::Ghost, onclick: move |_| onrecheck.call(()), "Check agent profiles again" }
                            }
                        }
                    }
                    // Keep one VaultControls mounted across step switches so drafts
                    // and browser broker-key verification survive leaving and returning.
                    // Run vault flows inline here (not in a nested modal dialog) so
                    // auto-advancing to the next step never hides an open top-layer modal.
                    div { hidden: !on_vault,
                        crate::pages::VaultControls {}
                    }
                    Cluster {
                        Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(shown > 0),
                            onclick: move |_| onchoose.call(shown.saturating_sub(1)), "Back" }
                        Button { variant: ButtonVariant::Secondary, availability: Availability::enabled_when(shown + 1 < total),
                            onclick: move |_| onchoose.call(shown + 1), "Next step" }
                    }
                }
            }
        }
    } }
}

/// One step in the list. Its button keeps one handler for as long as the row
/// lives, so the page re-rendering on every snapshot allocates none.
#[component]
fn SetupStep(step: Step, index: usize, current: bool, onchoose: EventHandler<usize>) -> Element {
    let choose = use_callback(move |()| onchoose.call(index));
    rsx! {
        Step { state: step_state(step.progress), current, action: StepAction::Button(choose),
            hint: (step.progress != Progress::Done).then(|| rsx! { "{step.progress.badge().0}" }),
            "{step.title}" }
    }
}

/// How a step's progress reads in the step list: only a finished step is complete,
/// and one this client cannot do here needs attention.
fn step_state(progress: Progress) -> StepState {
    match progress {
        Progress::Done => StepState::Complete,
        #[cfg(not(target_arch = "wasm32"))]
        Progress::Unavailable => StepState::Failed,
        _ => StepState::Upcoming,
    }
}

#[component]
fn StepItem(step: Step, onfollow: EventHandler<steps::Target>) -> Element {
    let (label, tone, icon) = step.progress.badge();
    let page = step.page.clone();
    let follow = use_callback(move |()| {
        if let Some(page) = page.clone() {
            onfollow.call(page);
        }
    });
    rsx! { ListItem {
        leading: rsx! { Icon { name: icon, size: IconSize::Sm } },
        headline: rsx! { "{step.title}" },
        supporting: rsx! { "{step.detail}" },
        trailing: rsx! { Badge { tone, "{label}" } },
        action: if step.page.is_some() { ListAction::Button(follow) } else { ListAction::None },
    } }
}

/// Native clients know before reading the broker whether the vault is on a
/// remote host; the web card learns that from its bridge and reports it.
fn initial_vault(progress: VaultProgress) -> Option<VaultSeen> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(seen) = native_vault(use_hook(crate::vault::placement), crate::terminal_mode()) {
        return Some(seen);
    }
    (progress.0)()
}

#[cfg(not(target_arch = "wasm32"))]
fn native_vault(placement: crate::vault::Placement, terminal: bool) -> Option<VaultSeen> {
    match placement {
        crate::vault::Placement::Remote(_) => Some(VaultSeen::Remote),
        // The vault card shows why it cannot read the setup.
        crate::vault::Placement::Unreadable(_)
        | crate::vault::Placement::NoProfile
        | crate::vault::Placement::Environment(_) => Some(VaultSeen::Unreadable),
        crate::vault::Placement::Local(_) if terminal => Some(VaultSeen::Unavailable),
        crate::vault::Placement::Local(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{
        Catalog, GatewayInfo, GatewayReport, MessengerKind, MessengerState, ModelInfo, ModelKey,
        ProviderApi, ProviderConfig, Snapshot,
    };
    use uuid::Uuid;

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn terminal_vault_checklist_is_unavailable_instead_of_checking_forever() {
        #[component]
        fn Item(step: Step) -> Element {
            rsx! { StepItem { step, onfollow: |_| {} } }
        }
        use crate::vault::Placement;
        let local = Placement::Local(std::env::temp_dir().join(text()));
        assert_eq!(native_vault(local.clone(), false), None);
        let seen = native_vault(local, true);
        assert_eq!(seen, Some(VaultSeen::Unavailable));
        for step in vault_steps(seen, Some(&stopped())) {
            assert_eq!(step.progress, Progress::Unavailable);
            assert_eq!(step.progress.badge().0, "Unavailable in TUI");
            assert!(step.detail.contains("agent206 vault --help"));
            assert_eq!(step.page, None);
            let mut dom = VirtualDom::new_with_props(Item, ItemProps { step });
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            assert!(html.contains("Unavailable in TUI"), "{html}");
            assert!(!html.contains("Checking"), "{html}");
        }
        for terminal in [true, false] {
            assert_eq!(
                native_vault(Placement::Remote(text()), terminal),
                Some(VaultSeen::Remote)
            );
            assert_eq!(
                native_vault(Placement::NoProfile, terminal),
                Some(VaultSeen::Unreadable)
            );
            assert_eq!(
                native_vault(
                    Placement::Unreadable(crate::vault_backend::unexpected().report),
                    terminal
                ),
                Some(VaultSeen::Unreadable)
            );
        }
    }

    fn text() -> String {
        Uuid::new_v4().to_string()
    }
    fn running(vault_paired: Option<bool>) -> GatewayReport {
        let info = GatewayInfo {
            pid: 1,
            version: text(),
            protocol: 1,
            uptime_seconds: 0,
            data_dir: text(),
            active_runs: 0,
            active_downloads: 0,
            accepting_work: None,
            vault_paired,
            tool_defaults: true,
            build: Some(a206_core::BUILD_ID.into()),
            active_background: 0,
            identity: None,
            model_sources: true,
            executable_replaced: false,
            pushes: false,
        };
        GatewayReport::new(text(), GatewayPhase::Running, Some(info), None)
    }
    fn stopped() -> GatewayReport {
        GatewayReport::new(text(), GatewayPhase::Stopped, None, None)
    }
    fn facts(
        exists: bool,
        unlocked: bool,
        totp_enrolled: Option<bool>,
        paired: Option<bool>,
    ) -> VaultSeen {
        VaultSeen::Facts(VaultFacts {
            exists,
            unlocked,
            totp_enrolled,
            paired,
        })
    }
    fn progress(steps: &[Step]) -> Vec<Progress> {
        steps.iter().map(|step| step.progress).collect()
    }
    /// A snapshot with one connection whose catalog lists one model until `expires_at`.
    fn connected(expires_at: u64) -> Snapshot {
        let mut snapshot = crate::empty_snapshot();
        let provider = Uuid::new_v4();
        snapshot.settings.providers.push(ProviderConfig {
            id: provider,
            label: text(),
            base_url: text(),
            credential: None,
            api: ProviderApi::default(),
            shared: false,
        });
        snapshot.catalogs.push(Catalog {
            provider,
            source: text(),
            fetched_at: 0,
            expires_at,
            models: vec![ModelInfo {
                key: ModelKey {
                    provider,
                    model: text(),
                },
                name: text(),
                context_limit: None,
                output_limit: None,
                input_cost_per_token: None,
                output_cost_per_token: None,
                reasoning: None,
                reasoning_efforts: vec![],
                reasoning_object: false,
                image_input: None,
            }],
            balance: None,
            balance_currency: None,
            token_balance: None,
        });
        snapshot
    }

    #[test]
    fn a_fresh_profile_lists_every_step_as_unfinished() {
        let snapshot = crate::empty_snapshot();
        let steps = steps(
            Some(&stopped()),
            Some(facts(false, false, None, None)),
            &snapshot,
            0,
            Some(&Ok(AgentProfiles::default())),
        );
        assert_eq!(
            progress(&steps),
            [
                Progress::ToDo,
                Progress::ToDo,
                Progress::ToDo,
                Progress::ToDo,
                Progress::ToDo,
                Progress::Optional,
                Progress::ToDo
            ]
        );
        assert!(unfinished(&snapshot, 0));
    }

    #[test]
    fn nothing_reported_is_checking_not_done() {
        let steps = steps(None, None, &crate::empty_snapshot(), 0, None);
        assert_eq!(progress(&steps[..4]), [Progress::Checking; 4]);
    }

    #[test]
    fn a_locked_vault_leaves_enrollment_unknown_and_pairing_to_do() {
        // The gateway still claims a pairing, but locking voids it.
        let report = running(Some(true));
        let [vault, totp, pair] = vault_steps(Some(facts(true, false, None, None)), Some(&report));
        assert_eq!(vault.progress, Progress::ToDo);
        assert_eq!(totp.progress, Progress::Unknown);
        assert_eq!(pair.progress, Progress::ToDo);
    }

    #[test]
    fn pairing_is_done_only_when_broker_and_gateway_both_confirm_it() {
        let unlocked = |paired| facts(true, true, Some(false), paired);
        let [vault, totp, pair] =
            vault_steps(Some(unlocked(Some(true))), Some(&running(Some(true))));
        assert_eq!(
            progress(&[vault, totp, pair]),
            [Progress::Done, Progress::Optional, Progress::Done]
        );
        // A token the gateway kept after another client locked and unlocked
        // the vault is not a pairing the broker accepts.
        let [_, _, pair] = vault_steps(Some(unlocked(None)), Some(&running(Some(true))));
        assert_eq!(pair.progress, Progress::Unknown);
        let [_, _, pair] = vault_steps(Some(unlocked(Some(true))), Some(&running(None)));
        assert_eq!(pair.progress, Progress::Unknown);
        for (broker, gateway) in [(Some(false), Some(true)), (Some(true), Some(false))] {
            let [_, _, pair] = vault_steps(Some(unlocked(broker)), Some(&running(gateway)));
            assert_eq!(pair.progress, Progress::ToDo, "{broker:?} {gateway:?}");
        }
        let [_, _, pair] = vault_steps(Some(unlocked(Some(true))), Some(&stopped()));
        assert_eq!(pair.progress, Progress::ToDo);
        assert!(pair.detail.contains("Start the gateway"), "{}", pair.detail);
    }

    #[test]
    fn a_remote_or_unreadable_vault_is_unknown() {
        for seen in [VaultSeen::Remote, VaultSeen::Unreadable] {
            assert_eq!(
                progress(&vault_steps(Some(seen), Some(&running(Some(true))))),
                [Progress::Unknown; 3]
            );
        }
    }

    #[test]
    fn a_provider_counts_only_while_its_catalog_is_current() {
        let expires_at = u64::from(Uuid::new_v4().as_fields().1) + 1;
        let mut snapshot = connected(expires_at);
        assert_eq!(
            provider_step(&snapshot, expires_at - 1).progress,
            Progress::Done
        );
        assert_eq!(
            provider_step(&snapshot, expires_at).progress,
            Progress::ToDo
        );
        assert!(unfinished(&snapshot, expires_at - 1), "no conversation yet");
        snapshot.catalogs.clear();
        assert_eq!(provider_step(&snapshot, 0).progress, Progress::ToDo);
    }

    #[test]
    fn everything_reported_done_completes_the_checklist() {
        let expires_at = u64::from(Uuid::new_v4().as_fields().1) + 1;
        let mut snapshot = connected(expires_at);
        snapshot
            .threads
            .push(a206_core::Thread::new(text(), a206_core::Mode::Chat));
        let steps = steps(
            Some(&running(Some(true))),
            Some(facts(true, true, Some(true), Some(true))),
            &snapshot,
            0,
            Some(&Ok(AgentProfiles {
                profiles: vec![a206_core::AgentProfile {
                    id: "helper".into(),
                    name: "Helper".into(),
                    description: None,
                    mode: None,
                    model: None,
                    connection: None,
                    capabilities: None,
                    instructions: String::new(),
                    digest: String::new(),
                }],
                problems: vec![],
            })),
        );
        assert_eq!(progress(&steps), [Progress::Done; 7]);
        assert!(!unfinished(&snapshot, 0));
    }

    #[test]
    fn agent_profile_step_distinguishes_checking_failure_and_optional_setup() {
        assert_eq!(agent_step(None).progress, Progress::Checking);
        let failure = Err(ErrorReport::new(ErrorKind::Unavailable, "offline"));
        assert_eq!(agent_step(Some(&failure)).progress, Progress::Unknown);
        let empty = Ok(AgentProfiles::default());
        let step = agent_step(Some(&empty));
        assert_eq!(step.progress, Progress::Optional);
        assert_eq!(step.page, Some(steps::Target::Page(Route::Prompts {})));
        assert!(step.detail.contains("without one"));
    }

    #[test]
    fn agent_profile_step_shows_mixed_file_failures() {
        let listing = AgentProfiles {
            profiles: vec![a206_core::AgentProfile {
                id: "reviewer".into(),
                name: "Reviewer".into(),
                description: None,
                mode: None,
                model: None,
                connection: None,
                capabilities: None,
                instructions: String::new(),
                digest: String::new(),
            }],
            problems: vec![a206_core::ProfileProblem {
                file: "planner.toml".into(),
                error: ErrorReport::new(ErrorKind::InvalidRequest, "Invalid mode"),
            }],
        };
        let step = agent_step(Some(&Ok(listing.clone())));
        assert_eq!(step.progress, Progress::ToDo);
        assert_eq!(step.page, Some(steps::Target::Page(Route::Prompts {})));
        assert!(step.detail.contains("profiles: 1"), "{}", step.detail);
        assert!(step.detail.contains("errors: 1"), "{}", step.detail);
        let mut dom = VirtualDom::new_with_props(
            ProfileProblems,
            ProfileProblemsProps {
                problems: listing.problems,
            },
        );
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("planner.toml cannot be used"), "{html}");
        assert!(html.contains("Invalid mode"), "{html}");
    }

    #[test]
    fn extras_are_recommended_until_the_snapshot_shows_them() {
        let none = Some(&Ok(vec![]));
        let mut snapshot = crate::empty_snapshot();
        assert_eq!(
            progress(&extras(&snapshot, true, none)),
            [Progress::Optional; 3]
        );
        snapshot.projects.push(a206_core::Project {
            id: Uuid::new_v4(),
            name: text(),
            root: text(),
            manager: Uuid::new_v4(),
        });
        let mut messenger = a206_core::MessengerConfig::new(text(), MessengerKind::ALL[0]);
        snapshot.settings.messengers.push(messenger.clone());
        let [project, off, _] = extras(&snapshot, true, none);
        assert_eq!(project.progress, Progress::Done);
        // Configured but off is not connected.
        assert_eq!(off.progress, Progress::Optional);
        assert!(off.detail.contains("turned off"), "{}", off.detail);
        messenger.enabled = true;
        snapshot.settings.messengers = vec![messenger.clone()];
        // Turned on is not connected: not started, failed or still connecting.
        for state in [
            None,
            Some(MessengerState::Failed),
            Some(MessengerState::Connecting),
            Some(MessengerState::WaitingForVault),
        ] {
            snapshot.messengers = state
                .map(|state| a206_core::MessengerStatus {
                    name: messenger.name.clone(),
                    state,
                    account: None,
                    failure: None,
                    refused: vec![],
                })
                .into_iter()
                .collect();
            let [_, on, _] = extras(&snapshot, true, none);
            assert_eq!(on.progress, Progress::Optional, "{state:?}");
            assert!(on.detail.contains(&messenger.name), "{}", on.detail);
        }
        // Another messenger's connection does not count for this one.
        snapshot.messengers[0].name = text();
        snapshot.messengers[0].state = MessengerState::Connected;
        assert_eq!(
            extras(&snapshot, true, none)[1].progress,
            Progress::Optional
        );
        snapshot.messengers[0].name = messenger.name.clone();
        // A stopped gateway's last report says nothing about now.
        snapshot.messengers[0].state = MessengerState::Connected;
        assert_eq!(
            extras(&snapshot, false, none)[1].progress,
            Progress::Unknown
        );
        // With nothing turned on there is nothing to be unsure about.
        snapshot.settings.messengers[0].enabled = false;
        assert_eq!(
            extras(&snapshot, false, none)[1].progress,
            Progress::Optional
        );
        snapshot.settings.messengers[0].enabled = true;
        let enabled = Ok(vec![SkillSummary {
            name: text(),
            enabled: true,
            ..Default::default()
        }]);
        assert_eq!(
            progress(&extras(&snapshot, true, Some(&enabled))),
            [Progress::Done; 3]
        );
    }

    #[test]
    fn a_skill_counts_only_while_the_gateway_offers_it() {
        let snapshot = crate::empty_snapshot();
        let skill = |read| extras(&snapshot, true, read).into_iter().last().unwrap();
        assert_eq!(skill(None).progress, Progress::Checking);
        let failed = Err(ErrorReport::new(ErrorKind::Protocol, text()));
        assert_eq!(skill(Some(&failed)).progress, Progress::Unknown);
        // An approval whose SKILL.md changed since is not offered.
        let changed = Ok(vec![SkillSummary {
            name: text(),
            changed: true,
            ..Default::default()
        }]);
        let step = skill(Some(&changed));
        assert_eq!(step.progress, Progress::Optional);
        assert!(step.detail.contains("Changed since"), "{}", step.detail);
    }

    #[test]
    fn the_page_walks_the_setup_steps_one_at_a_time() {
        crate::route::tests::configured();
        let html = crate::route::tests::render_page(crate::empty_snapshot(), || {
            rsx! { GetStartedDialog { onclose: |_| {} } }
        });
        // Nothing has reported yet, so nothing is counted as done.
        assert!(html.contains("0 of 7 done"), "{html}");
        // Every step is listed in order, and the first not yet done is on screen.
        let list = html
            .split("class=\"fc-steps fc-steps--vertical\"")
            .nth(1)
            .and_then(|rest| rest.split("</ol>").next())
            .unwrap_or_default();
        for title in [
            "Choose and start a gateway",
            steps::VAULT,
            steps::TOTP,
            steps::PAIR,
            "Connect a model provider",
            steps::PROFILES,
            steps::CONVERSATION,
        ] {
            assert!(list.contains(title), "{title} is listed: {list}");
        }
        assert_eq!(list.matches("aria-current=\"step\"").count(), 1, "{list}");
        // The gateway, first in the list, is the step on screen.
        assert!(
            list.starts_with("><li aria-current=\"step\" class=\"fc-steps__step\"><button"),
            "{list}"
        );
        assert!(
            html.contains("Step 1 of 7: Choose and start a gateway"),
            "{html}"
        );
        assert!(html.contains("Checking the configured gateway"), "{html}");
        // Pages open from a button: setup closes first, since the page may
        // be the one under it.
        assert!(html.contains(">Open Gateway</button>"), "{html}");
        // The vault card and the extras stay on the page, folded away.
        assert!(html.contains(">Vault<"), "{html}");
        assert!(html.contains("Connect a messenger"), "{html}");
        assert!(html.contains(">Connect a messenger</button>"), "{html}");
    }

    #[component]
    fn Flow(shown: usize) -> Element {
        let snapshot = crate::empty_snapshot();
        let steps = steps(None, None, &snapshot, 0, None);
        rsx! { SetupFlow { steps, shown, onchoose: |_| {}, no_conversations: true, onrecheck: |()| {}, onfollow: |_| {}, onclose: |_| {} } }
    }

    #[test]
    fn each_step_offers_what_finishes_it() {
        crate::route::tests::configured();
        let provider = crate::route::tests::render_page(crate::empty_snapshot(), || {
            rsx! { Flow { shown: 4 } }
        });
        assert!(
            provider.contains("Step 5 of 7: Connect a model provider"),
            "{provider}"
        );
        assert!(
            provider.contains(&format!(">Open {}</button>", Route::Providers {}.label())),
            "{provider}"
        );
        assert!(
            !provider.contains("disabled"),
            "Back and Next both work midway: {provider}"
        );
        let vault = crate::route::tests::render_page(crate::empty_snapshot(), || {
            rsx! { Flow { shown: 1 } }
        });
        assert!(vault.contains(">Vault</h3>"), "{vault}");
        assert!(!vault.contains("Use the vault controls below."), "{vault}");
        let last = crate::route::tests::render_page(crate::empty_snapshot(), || {
            rsx! { Flow { shown: 6 } }
        });
        assert!(last.contains(">Start a conversation</button>"), "{last}");
        // The last step has no next one.
        assert_eq!(last.matches(" disabled").count(), 1, "{last}");
    }
}
