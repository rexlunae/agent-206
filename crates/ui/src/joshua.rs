//! Joshua engine manager: multi-instance, multi-host `--model-dir` serving,
//! Hugging Face Hub GGUF browsing & verified downloading, and host deployment.

use crate::joshua_exposure::{ExposureSection, use_exposure_fields};
use crate::joshua_options::{JoshuaFeatures, ServeOptions};
use crate::{PageFrame, State, call, dispatch, error::ErrorNotice, route::Route, use_snapshot};
use a206_core::{
    Command, DEFAULT_JOSHUA_EXPERT_PLACEMENT, DEFAULT_JOSHUA_MODELS_DIR, DEFAULT_JOSHUA_N_CTX,
    DEFAULT_JOSHUA_PORT, Download, DownloadState, ErrorKind, ErrorReport, HubGgufFile,
    HubModelSummary, Id, JoshuaBackend, JoshuaExposure, JoshuaFlag, JoshuaHost, JoshuaHostBackends,
    JoshuaInstanceConfig, JoshuaInstanceState, JoshuaModelInfo, JoshuaOptionCatalog,
    JoshuaRunState, JoshuaServeOptions, MIN_JOSHUA_PORT, Reply,
};
use fc_dioxus::prelude::*;

const DEVICE_CHOICES: &[(&str, &str)] = &[
    ("", "Engine default"),
    ("auto", "Auto"),
    ("cpu", "CPU"),
    ("metal", "Metal"),
    ("cuda", "CUDA"),
    ("vulkan", "Vulkan"),
    ("opencl", "OpenCL"),
    ("sycl", "SYCL"),
];

const EXPERT_PLACEMENT_CHOICES: &[(&str, &str)] = &[
    ("auto", "Auto"),
    ("device", "Device (GPU)"),
    ("host", "Host (RAM, default)"),
];

/// Validation problem for the instance add/edit form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FormProblem {
    Name,
    LocalPort,
    SshEndpoint,
    RemotePort,
    ModelsDir,
    ContextLength,
    /// Embedded execution needs the local host.
    EmbeddedHost,
    /// An embedded instance cannot use a vault-credentialed API token.
    EmbeddedCredential,
    /// An embedded instance does not support distributed workers.
    EmbeddedWorkers,
    /// The settings for serving to outside tools cannot be used.
    Exposure,
}

/// Draft state for adding or editing a Joshua instance.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InstanceDraft {
    id: Option<Id>,
    name: String,
    is_ssh: bool,
    /// Run Joshua as a library in the gateway process instead of as a
    /// separate `joshua` executable (local host only).
    embedded: bool,
    ssh_endpoint: String,
    remote_port: String,
    local_port: String,
    models_dir: String,
    device: String,
    n_ctx: String,
    expert_placement: String,
    tool_call_parser: String,
    workers: String,
    /// Every other `joshua serve` flag, edited from Joshua's option catalog.
    flags: Vec<JoshuaFlag>,
    credential: String,
    auto_register_provider: bool,
    /// `None` builds the host's recommended backends.
    build_backends: Option<Vec<JoshuaBackend>>,
    /// The host's probed backends, shown beside the choice.
    host_backends: Option<JoshuaHostBackends>,
    /// Serving the engine to outside tools (embedded only).
    expose: Option<JoshuaExposure>,
}

impl InstanceDraft {
    fn local_preset(next_port: u16) -> Self {
        Self {
            id: None,
            name: "Local Joshua".to_owned(),
            is_ssh: false,
            embedded: false,
            ssh_endpoint: String::new(),
            remote_port: DEFAULT_JOSHUA_PORT.to_string(),
            local_port: next_port.to_string(),
            models_dir: DEFAULT_JOSHUA_MODELS_DIR.to_owned(),
            device: String::new(),
            n_ctx: String::new(),
            expert_placement: "host".to_owned(),
            tool_call_parser: String::new(),
            workers: String::new(),
            flags: Vec::new(),
            credential: String::new(),
            auto_register_provider: true,
            build_backends: None,
            expose: None,
            host_backends: None,
        }
    }

    fn ssh_preset(next_port: u16) -> Self {
        Self {
            name: "Remote Joshua".to_owned(),
            is_ssh: true,
            ..Self::local_preset(next_port)
        }
    }

    fn from_state(instance: &JoshuaInstanceState) -> Self {
        Self {
            host_backends: instance.host_backends.clone(),
            ..Self::from_config(&instance.config)
        }
    }

    fn from_config(config: &JoshuaInstanceConfig) -> Self {
        let (is_ssh, ssh_endpoint, remote_port) = match &config.host {
            JoshuaHost::Local => (false, String::new(), DEFAULT_JOSHUA_PORT.to_string()),
            JoshuaHost::Ssh {
                endpoint,
                remote_port,
            } => (true, endpoint.clone(), remote_port.to_string()),
        };
        Self {
            id: Some(config.id),
            name: config.name.clone(),
            is_ssh,
            embedded: config.embedded,
            ssh_endpoint,
            remote_port,
            local_port: config.local_port.to_string(),
            models_dir: config.models_dir.clone(),
            device: config.options.device.clone().unwrap_or_default(),
            n_ctx: config
                .options
                .n_ctx
                .map(|v| v.to_string())
                .unwrap_or_default(),
            // A missing placement is the default, host, shown as chosen so
            // saving states it; the CLI's aliases (`gpu`, `vram`, `cpu`,
            // `ram`) map to the options the picker offers.
            expert_placement: match config.options.expert_placement.as_deref().map(str::trim) {
                Some("gpu" | "vram") => "device".to_owned(),
                Some("cpu" | "ram") | None => "host".to_owned(),
                Some(placement) => placement.to_owned(),
            },
            tool_call_parser: config.options.tool_call_parser.clone().unwrap_or_default(),
            workers: config.options.workers.join(", "),
            flags: config.options.flag_list().to_vec(),
            credential: config.credential.clone().unwrap_or_default(),
            auto_register_provider: config.auto_register_provider,
            build_backends: config.build_backends.clone(),
            host_backends: None,
            expose: config.expose.clone(),
        }
    }

    fn validate(&self) -> Result<JoshuaInstanceConfig, FormProblem> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(FormProblem::Name);
        }
        let local_port = self
            .local_port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p >= MIN_JOSHUA_PORT)
            .ok_or(FormProblem::LocalPort)?;
        let models_dir = self.models_dir.trim();
        if models_dir.is_empty() || models_dir.contains("..") {
            return Err(FormProblem::ModelsDir);
        }
        let host = if self.is_ssh {
            let endpoint = self.ssh_endpoint.trim();
            if endpoint.is_empty() {
                return Err(FormProblem::SshEndpoint);
            }
            let remote_port = self
                .remote_port
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p >= MIN_JOSHUA_PORT)
                .ok_or(FormProblem::RemotePort)?;
            JoshuaHost::Ssh {
                endpoint: endpoint.to_owned(),
                remote_port,
            }
        } else {
            JoshuaHost::Local
        };
        let n_ctx = {
            let trimmed = self.n_ctx.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(
                    trimmed
                        .parse::<u32>()
                        .ok()
                        .filter(|v| *v > 0)
                        .ok_or(FormProblem::ContextLength)?,
                )
            }
        };
        let device = (!self.device.trim().is_empty()).then(|| self.device.trim().to_owned());
        let expert_placement = (!self.expert_placement.trim().is_empty())
            .then(|| self.expert_placement.trim().to_owned());
        let tool_call_parser = (!self.tool_call_parser.trim().is_empty())
            .then(|| self.tool_call_parser.trim().to_owned());
        let workers: Vec<String> = self
            .workers
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let credential =
            (!self.credential.trim().is_empty()).then(|| self.credential.trim().to_owned());
        if self.embedded {
            // The engine runs inside the gateway: there is no SSH account to
            // embed it on, no vault-brokered token to hand it, and no
            // distributed workers.
            if self.is_ssh {
                return Err(FormProblem::EmbeddedHost);
            }
            if credential.is_some() {
                return Err(FormProblem::EmbeddedCredential);
            }
            if !workers.is_empty() {
                return Err(FormProblem::EmbeddedWorkers);
            }
        }
        if let Some(expose) = &self.expose
            && (!self.embedded || expose.validate().is_err())
        {
            return Err(FormProblem::Exposure);
        }
        Ok(JoshuaInstanceConfig {
            id: self.id.unwrap_or_else(Id::new_v4),
            name: name.to_owned(),
            host,
            embedded: self.embedded,
            local_port,
            models_dir: models_dir.to_owned(),
            options: JoshuaServeOptions {
                device,
                n_ctx,
                expert_placement,
                tool_call_parser,
                workers,
                flags: Some(self.flags.clone()),
            },
            credential,
            auto_register_provider: self.auto_register_provider,
            build_backends: self.build_backends.clone(),
            expose: self.expose.clone(),
        })
    }
}

fn backend_names(backends: &[JoshuaBackend]) -> String {
    if backends.is_empty() {
        return "none".to_owned();
    }
    backends
        .iter()
        .map(|backend| backend.label())
        .collect::<Vec<_>>()
        .join(", ")
}

/// What an install builds, in words: the chosen backends, or what the host
/// probe recommends.
fn build_summary(config: &JoshuaInstanceConfig, host: Option<&JoshuaHostBackends>) -> String {
    match (&config.build_backends, host) {
        (Some(chosen), _) if chosen.is_empty() => "CPU only (chosen)".to_owned(),
        (Some(chosen), _) => format!("{} (chosen)", backend_names(chosen)),
        (None, Some(host)) if host.recommended().is_empty() => {
            "Automatic: CPU only on this host".to_owned()
        }
        (None, Some(host)) => format!("Automatic: {}", backend_names(&host.recommended())),
        (None, None) => "Automatic: checked when installing".to_owned(),
    }
}

/// The host's recommended build in words, with its `cargo install` flags.
fn recommended_line(host: &JoshuaHostBackends) -> String {
    let wanted = host.recommended();
    if wanted.is_empty() {
        format!("CPU only ({})", build_flags(&[]))
    } else {
        format!("{} ({})", backend_names(&wanted), build_flags(&wanted))
    }
}

/// The backends the next install builds: the chosen ones, else the host's
/// recommendation once the host has been probed.
fn wanted_backends(
    config: &JoshuaInstanceConfig,
    host: Option<&JoshuaHostBackends>,
) -> Option<Vec<JoshuaBackend>> {
    let mut wanted = match (&config.build_backends, host) {
        (Some(chosen), _) => chosen.clone(),
        (None, Some(host)) => host.recommended(),
        (None, None) => return None,
    };
    wanted.sort_unstable();
    wanted.dedup();
    Some(wanted)
}

/// The `cargo install` flags that build `backends`, as the install runs them.
fn build_flags(backends: &[JoshuaBackend]) -> String {
    // Installs also build the features that need no GPU toolkit.
    let mut features: Vec<&str> = backends.iter().map(|b| b.feature()).collect();
    features.extend(["distributed", "tls"]);
    features.sort_unstable();
    features.dedup();
    format!("--features {}", features.join(","))
}

/// Why the installed binary should be rebuilt, if it should: it was built
/// without the backends this instance now wants, or outside Agent 206 (so
/// its GPU support is unknown) on a host where a GPU backend is wanted.
fn rebuild_reason(instance: &JoshuaInstanceState) -> Option<String> {
    // An embedded engine is compiled into Agent 206: there is no installed
    // binary to rebuild.
    if instance.config.embedded {
        return None;
    }
    instance.installed_version.as_ref()?;
    if instance.behind_latest()
        && let (Some(installed), Some(latest)) =
            (&instance.installed_commit, &instance.latest_commit)
    {
        return Some(format!(
            "The installed joshua was built from commit {}, but the newest is {}. Reinstall to update it.",
            short_commit(installed),
            short_commit(latest)
        ));
    }
    let wanted = wanted_backends(&instance.config, instance.host_backends.as_ref())?;
    match &instance.built_backends() {
        None if wanted.is_empty() => None,
        None => Some(format!(
            "This joshua was not built by Agent 206, so it may lack {} support. Reinstall to build it with {}.",
            backend_names(&wanted),
            build_flags(&wanted)
        )),
        Some(installed) => {
            let mut installed = installed.clone();
            installed.sort_unstable();
            installed.dedup();
            (installed != wanted).then(|| {
                let has = if installed.is_empty() {
                    "CPU only".to_owned()
                } else {
                    backend_names(&installed)
                };
                let wants = if wanted.is_empty() {
                    "CPU only".to_owned()
                } else {
                    backend_names(&wanted)
                };
                format!(
                    "The installed build has {has}, but this instance should use {wants}. Reinstall to rebuild it with {}.",
                    build_flags(&wanted)
                )
            })
        }
    }
}

/// A commit id as people read it: its first 7 characters.
fn short_commit(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

/// One backend's build checkbox, its own component so it owns its memo.
#[component]
fn BackendChoice(backend: JoshuaBackend, mut selected: Signal<Vec<JoshuaBackend>>) -> Element {
    let checked = use_memo(move || CheckState::from(selected.read().contains(&backend)));
    let label = if backend.experimental() {
        format!("{} (experimental)", backend.label())
    } else {
        backend.label().to_owned()
    };
    rsx! {
        Checkbox {
            label: rsx! { "{label}" },
            checked: ReadSignal::from(checked),
            onchange: move |on: bool| {
                let mut list = selected.write();
                list.retain(|b| *b != backend);
                if on {
                    list.push(backend);
                    list.sort_unstable();
                }
            },
        }
    }
}

fn next_free_port(instances: &[JoshuaInstanceState]) -> u16 {
    let mut port = DEFAULT_JOSHUA_PORT;
    while instances.iter().any(|i| i.config.local_port == port) && port < u16::MAX {
        port += 1;
    }
    port
}

fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if bytes as f64 >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB)
    } else if bytes as f64 >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.0} KiB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_count(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

fn run_state_badge(state: &JoshuaRunState) -> (BadgeTone, &'static str) {
    match state {
        JoshuaRunState::Stopped => (BadgeTone::Neutral, "Stopped"),
        JoshuaRunState::Starting => (BadgeTone::Warning, "Starting"),
        JoshuaRunState::Running { managed: true, .. } => (BadgeTone::Success, "Running"),
        JoshuaRunState::Running { managed: false, .. } => (BadgeTone::Info, "External"),
        JoshuaRunState::Error { .. } => (BadgeTone::Danger, "Error"),
    }
}

/// Joshua engine manager content, rendered inside Settings → Joshua and `/joshua`.
#[component]
pub(crate) fn JoshuaContent() -> Element {
    let instances_memo = use_snapshot(|s| s.joshua_instances.clone());
    let downloads_memo = use_snapshot(|s| s.downloads.clone());
    let instances = instances_memo.read();
    let downloads = downloads_memo.read();

    let mut selected_id = use_signal(|| None::<Id>);
    let mut form_draft = use_signal(|| None::<InstanceDraft>);
    let active_tab = use_signal(|| "models".to_owned());
    let mut action_error = use_signal(|| None::<ErrorReport>);
    let busy = use_signal(|| false);
    crate::overlays::DialogBusy::use_guard(form_draft().is_some() || busy());

    let selected = selected_id()
        .and_then(|id| instances.iter().find(|i| i.config.id == id))
        .or_else(|| instances.first())
        .cloned();

    let next_port = next_free_port(&instances);

    rsx! {
        Stack {
            if let Some(report) = action_error() {
                ErrorNotice {
                    report,
                    title: "Joshua operation failed".to_owned(),
                    dismiss: move |()| action_error.set(None),
                }
            }
            if instances.is_empty() {
                EmptyState {
                    title: rsx! { "No Joshua engines configured" },
                    body: rsx! { "Add a local or SSH Joshua instance to serve a directory of GGUF models, browse and download models from Hugging Face, and use them as chat providers." },
                    actions: rsx! {
                        Cluster {
                            Button {
                                id: "joshua-add-local",
                                variant: ButtonVariant::Primary,
                                aria_haspopup: "dialog",
                                onclick: move |_| form_draft.set(Some(InstanceDraft::local_preset(next_port))),
                                "Add local Joshua"
                            }
                            Button {
                                id: "joshua-add-ssh",
                                variant: ButtonVariant::Secondary,
                                aria_haspopup: "dialog",
                                onclick: move |_| form_draft.set(Some(InstanceDraft::ssh_preset(next_port))),
                                "Add SSH host"
                            }
                        }
                    }
                }
            } else {
                div { class: "a206-joshua-layout",
                    // Left rail: instance list
                    Stack { gap: StackGap::S2,
                        Cluster { justify: ClusterJustify::Between,
                            Text { tag: HtmlTag::Span, tone: TextTone::Muted,
                                "Instances ({instances.len()})"
                            }
                            Button {
                                variant: ButtonVariant::Secondary,
                                aria_haspopup: "dialog",
                                onclick: move |_| form_draft.set(Some(InstanceDraft::local_preset(next_port))),
                                "Add instance"
                            }
                        }
                        for inst in instances.iter() {
                            {
                                let id = inst.config.id;
                                let is_active = selected.as_ref().is_some_and(|s| s.config.id == id);
                                let (tone, status_label) = run_state_badge(&inst.run_state);
                                let host_label = inst.config.host.summary();
                                let loaded = inst.loaded_count();
                                let total = inst.models.len();
                                let cls = if is_active {
                                    "a206-joshua-item a206-joshua-item--active"
                                } else {
                                    "a206-joshua-item"
                                };
                                rsx! {
                                    button {
                                        key: "{id}",
                                        r#type: "button",
                                        class: cls,
                                        aria_current: is_active.then_some("true"),
                                        onclick: move |_| {
                                            selected_id.set(Some(id));
                                            action_error.set(None);
                                        },
                                        Cluster { justify: ClusterJustify::Between,
                                            strong { "{inst.config.name}" }
                                            Badge { tone, dot: true, "{status_label}" }
                                        }
                                        Text { tag: HtmlTag::Span, tone: TextTone::Muted,
                                            "{host_label} · :{inst.config.local_port}"
                                        }
                                        Text { tag: HtmlTag::Span, tone: TextTone::Muted,
                                            "{loaded} loaded · {total} available"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Right workspace: selected instance header + tabs
                    if let Some(instance) = selected {
                        {
                            let inst_id = instance.config.id;
                            let inst_downloads: Vec<Download> = downloads
                                .iter()
                                .filter(|d| d.joshua_instance == Some(inst_id))
                                .cloned()
                                .collect();
                            rsx! {
                                InstanceWorkspace {
                                    instance,
                                    downloads: inst_downloads,
                                    active_tab,
                                    busy,
                                    action_error,
                                    onedit: move |draft: InstanceDraft| {
                                        form_draft.set(Some(draft));
                                    },
                                }
                            }
                        }
                    }
                }
            }

            if let Some(draft) = form_draft() {
                InstanceFormDialog {
                    initial: draft,
                    action_error,
                    onclose: move |()| form_draft.set(None),
                    onsaved: move |saved_id: Id| {
                        selected_id.set(Some(saved_id));
                        form_draft.set(None);
                    },
                }
            }
        }
    }
}

#[component]
fn InstanceWorkspace(
    instance: JoshuaInstanceState,
    downloads: Vec<Download>,
    mut active_tab: Signal<String>,
    mut busy: Signal<bool>,
    mut action_error: Signal<Option<ErrorReport>>,
    onedit: EventHandler<InstanceDraft>,
) -> Element {
    let overlays = crate::overlays::Overlays::listener();
    let state = use_context::<State>();
    let navigator = use_navigator();
    let id = instance.config.id;
    let (tone, status_label) = run_state_badge(&instance.run_state);
    let managed_running = instance.run_state.is_managed_running();
    let starting = matches!(instance.run_state, JoshuaRunState::Starting);
    let controllable_owned = managed_running || starting;
    let external = instance.run_state.is_external();
    let running = instance.run_state.is_running();

    let run_cmd = use_callback(move |cmd: Command| {
        if busy() {
            return;
        }
        action_error.set(None);
        busy.set(true);
        spawn(async move {
            match call(cmd).await {
                Ok(_) => crate::refresh(state).await,
                Err(report) => action_error.set(Some(report)),
            }
            busy.set(false);
        });
    });

    let tab_value = use_memo(move || Some(active_tab()));

    rsx! {
        Stack {
            Card {
                CardHeader {
                    Cluster { justify: ClusterJustify::Between,
                        Stack { gap: StackGap::S1,
                            Cluster {
                                CardTitle { "{instance.config.name}" }
                                Badge { tone, dot: true, "{status_label}" }
                                Badge { tone: BadgeTone::Neutral, "{instance.config.host.summary()}" }
                                if instance.config.embedded {
                                    Badge { tone: BadgeTone::Accent, "Embedded" }
                                }
                                if let Some(ref ver) = instance.installed_version {
                                    Badge { tone: BadgeTone::Accent, "{ver}" }
                                }
                                if instance.provider_id.is_some() {
                                    if running {
                                        Badge { tone: BadgeTone::Success, "Provider active" }
                                    } else {
                                        Badge { tone: BadgeTone::Neutral, "Provider linked (stopped)" }
                                    }
                                }
                            }
                            Text { tag: HtmlTag::Span, tone: TextTone::Muted,
                                "{instance.config.api_base_url()} · dir: {instance.config.models_dir}"
                            }
                        }
                    }
                }
                CardFooter {
                    Cluster {
                        if !running && !starting {
                            Button {
                                variant: ButtonVariant::Primary,
                                busy: busy(),
                                onclick: move |_| run_cmd.call(Command::StartJoshuaInstance { id }),
                                "Start"
                            }
                        }
                        if managed_running {
                            Button {
                                variant: ButtonVariant::Secondary,
                                busy: busy(),
                                onclick: move |_| run_cmd.call(Command::RestartJoshuaInstance { id }),
                                "Restart"
                            }
                        }
                        if controllable_owned {
                            Button {
                                variant: ButtonVariant::Secondary,
                                availability: Availability::enabled_when(!busy()),
                                onclick: move |_| run_cmd.call(Command::StopJoshuaInstance { id }),
                                "Stop"
                            }
                        }
                        Button {
                            variant: ButtonVariant::Ghost,
                            availability: Availability::enabled_when(!busy()),
                            onclick: move |_| run_cmd.call(Command::RefreshJoshuaInstance { id }),
                            "Refresh"
                        }
                        // Always offered for a process instance: a rebuild is
                        // the fix for a broken, stale or wrongly built joshua,
                        // whatever its state. An embedded engine is this build.
                        if !instance.config.embedded {
                            Button {
                                variant: ButtonVariant::Ghost,
                                busy: instance.deploy_running,
                                availability: Availability::enabled_when(!busy() && !instance.deploy_running),
                                onclick: move |_| {
                                    active_tab.set("deploy".to_owned());
                                    run_cmd.call(Command::InstallJoshua { id, update: true });
                                },
                                if instance.installed_version.is_some() { "Reinstall Joshua" } else { "Install Joshua" }
                            }
                        }
                        Button {
                            variant: ButtonVariant::Ghost,
                            availability: Availability::enabled_when(!busy()),
                            aria_haspopup: "dialog",
                            onclick: {
                                let draft = InstanceDraft::from_state(&instance);
                                move |_| onedit.call(draft.clone())
                            },
                            "Edit"
                        }
                        if running && let Some(provider_id) = instance.provider_id {
                            {
                                let loaded_model = instance
                                    .models
                                    .iter()
                                    .find(|m| m.loaded)
                                    .map(|m| m.id.clone());
                                rsx! {
                                    Button {
                                        variant: ButtonVariant::Primary,
                                        onclick: move |_| {
                                            if !crate::desktop_windows::request_start_chat(
                                                provider_id,
                                                loaded_model.clone(),
                                            ) {
                                                if let Some(overlays) = overlays {
                                                    overlays.close_all();
                                                }
                                                crate::client::start_chat_with_provider(
                                                    state,
                                                    provider_id,
                                                    loaded_model.clone(),
                                                );
                                            }
                                        },
                                        Icon { name: IconName::Sparkles, size: IconSize::Sm } "Start chat"
                                    }
                                }
                            }
                        }
                        if instance.provider_id.is_some() {
                            Button {
                                id: "joshua-discover-models",
                                variant: ButtonVariant::Ghost,
                                onclick: move |_| {
                                    if let Some(overlays) = overlays {
                                        overlays.open_settings(crate::overlays::SettingsSection::Connections);
                                    } else {
                                        navigator.push(Route::Providers {});
                                    }
                                },
                                "View connection"
                            }
                        }
                        Button {
                            variant: ButtonVariant::Ghost,
                            availability: Availability::enabled_when(!busy() && !controllable_owned),
                            onclick: move |_| run_cmd.call(Command::DeleteJoshuaInstance { id }),
                            "Remove"
                        }
                    }
                }
            }

            if external {
                Text { tag: HtmlTag::P, tone: TextTone::Muted, role: "status",
                    "An externally-started Joshua server is answering on this port. Agent 206 will not stop it. You can still install or reinstall Joshua; the server picks up the new build when it restarts."
                }
            } else if !running && !starting && !instance.config.embedded && instance.installed_version.is_none() && !instance.deploy_running {
                Alert {
                    tone: AlertTone::Info,
                    title: rsx! { "Joshua binary not detected yet" },
                    p { "Install Joshua on this host first, or click Refresh if it is already installed." }
                    Cluster {
                        Button {
                            size: ButtonSize::Sm,
                            variant: ButtonVariant::Primary,
                            availability: Availability::enabled_when(!busy()),
                            onclick: move |_| {
                                active_tab.set("deploy".to_owned());
                                run_cmd.call(Command::InstallJoshua { id, update: true });
                            },
                            "Install Joshua"
                        }
                        Button {
                            size: ButtonSize::Sm,
                            variant: ButtonVariant::Ghost,
                            onclick: move |_| active_tab.set("deploy".to_owned()),
                            "Open Deploy & Config"
                        }
                    }
                }
            }

            Tabs {
                label: name!("Joshua instance views"),
                value: ReadSignal::from(tab_value),
                onchange: move |next: String| active_tab.set(next),
                tabs: rsx! {
                    Tab { value: "models", "Models ({instance.models.len()})" }
                    Tab { value: "hub", "Browse Hub" }
                    Tab { value: "deploy", "Deploy & Config" }
                },
                TabPanel { value: "models",
                    ModelsTab {
                        instance: instance.clone(),
                        downloads,
                        busy,
                        oncommand: move |cmd| run_cmd.call(cmd),
                        onbrowse: move |()| active_tab.set("hub".to_owned()),
                    }
                }
                TabPanel { value: "hub",
                    HubBrowserTab {
                        instance_id: id,
                        instance_name: instance.config.name.clone(),
                        action_error,
                        onstarted_download: move |()| active_tab.set("models".to_owned()),
                    }
                }
                TabPanel { value: "deploy",
                    DeployTab {
                        instance: instance.clone(),
                        busy,
                        oncommand: move |cmd| run_cmd.call(cmd),
                        onedit,
                    }
                }
            }
        }
    }
}

#[component]
fn ModelsTab(
    instance: JoshuaInstanceState,
    downloads: Vec<Download>,
    busy: Signal<bool>,
    oncommand: EventHandler<Command>,
    onbrowse: EventHandler<()>,
) -> Element {
    let state = use_context::<State>();
    let instance_id = instance.config.id;
    let running = instance.run_state.is_running();
    let mut load_target = use_signal(|| None::<JoshuaModelInfo>);

    let run_cmd = move |cmd: Command| oncommand.call(cmd);

    rsx! {
        Stack {
            // Active or recent transfers targeting this instance
            for download in downloads.iter() {
                {
                    let dl_id = download.id;
                    let active = matches!(download.state, DownloadState::Queued | DownloadState::Running);
                    let (tone, label) = match download.state {
                        DownloadState::Queued => (BadgeTone::Neutral, "Queued"),
                        DownloadState::Running => (BadgeTone::Accent, "Downloading"),
                        DownloadState::Complete => (BadgeTone::Success, "Done"),
                        DownloadState::Failed => (BadgeTone::Danger, "Failed"),
                        DownloadState::Cancelled => (BadgeTone::Warning, "Cancelled"),
                    };
                    let meta_text = match download.total {
                        Some(total) if total > 0 => format!("{} / {}", format_bytes(download.received), format_bytes(total)),
                        _ => format!("{} received", format_bytes(download.received)),
                    };
                    rsx! {
                        Transfer {
                            key: "{dl_id}",
                            label: name!("Model download progress"),
                            title: rsx! { "{download.name}" },
                            meta: rsx! { "{meta_text}" },
                            progress: download.total.filter(|t| *t > 0).map(|total| ProgressValue::Of {
                                value: download.received as f64,
                                max: total as f64,
                            }),
                            status: rsx! { Badge { tone, dot: true, "{label}" } },
                            actions: rsx! {
                                if active {
                                    Button {
                                        variant: ButtonVariant::Ghost,
                                        onclick: move |_| dispatch(state, Command::CancelDownload { id: dl_id }),
                                        "Cancel"
                                    }
                                }
                            },
                            if let Some(error) = download.failure_report() {
                                ErrorNotice { report: error, title: "Model download failed".to_owned() }
                            }
                        }
                    }
                }
            }

            if running {
                Text { tag: HtmlTag::P, tone: TextTone::Muted,
                    "Models in {instance.config.models_dir} load automatically on first request, or pre-load them below."
                }
            }

            if instance.models.is_empty() {
                EmptyState {
                    compact: true,
                    title: rsx! { "No GGUF models found" },
                    body: rsx! { "Download a GGUF model from Hugging Face Hub into {instance.config.models_dir}." },
                    actions: rsx! {
                        Button {
                            variant: ButtonVariant::Primary,
                            onclick: move |_| onbrowse.call(()),
                            "Browse Hugging Face Hub"
                        }
                    }
                }
            } else {
                Card {
                    CardBody {
                        for model in instance.models.iter() {
                            {
                                let model_id = model.id.clone();
                                let model_path = model.path.clone();
                                let model_to_load = model.clone();
                                let is_loaded = model.loaded;
                                rsx! {
                                    div { key: "{model_id}", class: "a206-joshua-row",
                                        Stack { gap: StackGap::S1,
                                            Cluster {
                                                strong { "{model.id}" }
                                                if let Some(ref q) = model.quantization {
                                                    Badge { tone: BadgeTone::Info, "{q}" }
                                                }
                                                if is_loaded {
                                                    Badge { tone: BadgeTone::Success, dot: true, "Loaded" }
                                                } else {
                                                    Badge { tone: BadgeTone::Neutral, "On disk" }
                                                }
                                                if let Some(ref backend) = model.backend {
                                                    Badge { tone: BadgeTone::Accent, "{backend}" }
                                                }
                                            }
                                            Cluster {
                                                if let Some(bytes) = model.size_bytes {
                                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "{format_bytes(bytes)}" }
                                                }
                                                if let Some(ctx) = model.n_ctx {
                                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "ctx {ctx}" }
                                                }
                                                if let Some(max) = model.max_context_length {
                                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "max {max}" }
                                                }
                                                if let (Some(in_f), Some(max_c)) = (model.in_flight, model.max_concurrency) {
                                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "active {in_f}/{max_c}" }
                                                }
                                            }
                                        }
                                        Cluster {
                                            if running && is_loaded {
                                                Button {
                                                    variant: ButtonVariant::Secondary,
                                                    availability: Availability::enabled_when(!busy()),
                                                    onclick: {
                                                        let id = model_id.clone();
                                                        move |_| run_cmd(Command::UnloadJoshuaModel {
                                                            instance_id,
                                                            model_id: id.clone(),
                                                        })
                                                    },
                                                    "Unload"
                                                }
                                            } else if running {
                                                Button {
                                                    variant: ButtonVariant::Secondary,
                                                    availability: Availability::enabled_when(!busy()),
                                                    onclick: {
                                                        let model = model_to_load.clone();
                                                        move |_| load_target.set(Some(model.clone()))
                                                    },
                                                    "Load"
                                                }
                                            }
                                            if !is_loaded && let Some(path) = model_path {
                                                Button {
                                                    variant: ButtonVariant::Ghost,
                                                    availability: Availability::enabled_when(!busy()),
                                                    onclick: move |_| run_cmd(Command::DeleteJoshuaModel {
                                                        instance_id,
                                                        path: path.clone(),
                                                    }),
                                                    "Delete file"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(model) = load_target() {
            LoadModelDialog {
                instance_id,
                model,
                default_n_ctx: instance
                    .config
                    .options
                    .n_ctx
                    .filter(|v| *v > 0)
                    .unwrap_or(DEFAULT_JOSHUA_N_CTX),
                onclose: move |()| load_target.set(None),
            }
        }
    }
}

/// Parse the optional context window a model is loaded with; empty defers to
/// the instance's `--n-ctx`.
fn parse_load_context_window(raw: &str) -> Result<Option<u32>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u32>()
        .ok()
        .filter(|value| *value > 0)
        .map(Some)
        .ok_or("Enter a positive integer.")
}

#[component]
fn LoadModelDialog(
    instance_id: Id,
    model: JoshuaModelInfo,
    default_n_ctx: u32,
    onclose: EventHandler<()>,
) -> Element {
    crate::overlays::DialogBusy::use_guard(true);
    let state = try_consume_context::<State>();
    let model_id = model.id.clone();
    let default_for_placeholder = model.n_ctx.filter(|v| *v > 0).unwrap_or(default_n_ctx);
    let hint = match model.max_context_length {
        Some(max) => format!(
            "Context window in tokens (prompt + generated). Empty uses the instance default of {default_n_ctx} tokens; this model was trained with up to {max} tokens."
        ),
        None => format!(
            "Context window in tokens (prompt + generated). Empty uses the instance default of {default_n_ctx} tokens."
        ),
    };
    let mut context_window = use_signal(String::new);
    let mut problem = use_signal(|| None::<&'static str>);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut saving = use_signal(|| false);
    let submit = move |_| {
        if saving() {
            return;
        }
        match parse_load_context_window(&context_window()) {
            Ok(n_ctx) => {
                problem.set(None);
                failure.set(None);
                saving.set(true);
                let model_id = model_id.clone();
                spawn(async move {
                    match call(Command::LoadJoshuaModel {
                        instance_id,
                        model: model_id,
                        n_ctx,
                    })
                    .await
                    {
                        Ok(_) => {
                            if let Some(state) = state {
                                crate::refresh(state).await;
                            }
                            onclose.call(());
                        }
                        Err(report) => failure.set(Some(report)),
                    }
                    saving.set(false);
                });
            }
            Err(message) => problem.set(Some(message)),
        }
    };
    rsx! {
        Dialog {
            open: true,
            onclose: move |_| if !saving() { onclose.call(()) },
            size: DialogSize::Md,
            title: rsx! { "Load {model.id}" },
            description: rsx! { "Load this model with its own context window; it becomes a selectable chat model once loaded." },
            footer: rsx! {
                Button {
                    variant: ButtonVariant::Ghost,
                    availability: Availability::enabled_when(!saving()),
                    onclick: move |_| onclose.call(()),
                    "Cancel"
                }
                Button {
                    variant: ButtonVariant::Primary,
                    busy: saving(),
                    onclick: submit,
                    "Load model"
                }
            },
            Stack {
                Field {
                    label: rsx! { "Context window (n_ctx)" },
                    hint: rsx! { "{hint}" },
                    error: problem().map(|message| rsx! { "{message}" }),
                    Input {
                        value: ReadSignal::from(context_window),
                        invalid: problem().is_some() || failure().is_some(),
                        r#type: InputType::Text,
                        placeholder: default_for_placeholder.to_string(),
                        oninput: move |v| {
                            context_window.set(v);
                            problem.set(None);
                        },
                    }
                }
                if let Some(report) = failure() {
                    ErrorNotice { report, title: "Could not load the model".to_owned() }
                }
            }
        }
    }
}

#[component]
fn HubBrowserTab(
    instance_id: Id,
    instance_name: String,
    mut action_error: Signal<Option<ErrorReport>>,
    onstarted_download: EventHandler<()>,
) -> Element {
    let mut query = use_signal(String::new);
    let mut searching = use_signal(|| false);
    let mut results = use_signal(Vec::<HubModelSummary>::new);
    let mut selected_repo = use_signal(|| None::<String>);
    let mut loading_files = use_signal(|| false);
    let mut repo_files = use_signal(Vec::<HubGgufFile>::new);
    let mut queueing = use_signal(|| None::<String>);

    let mut do_search = move || {
        let q = query().trim().to_owned();
        if q.is_empty() || searching() {
            return;
        }
        action_error.set(None);
        searching.set(true);
        selected_repo.set(None);
        repo_files.set(Vec::new());
        spawn(async move {
            match call(Command::SearchModelHub {
                query: q,
                limit: 20,
            })
            .await
            {
                Ok(Reply::HubModels(list)) => results.set(list),
                Ok(_) => {}
                Err(report) => action_error.set(Some(report)),
            }
            searching.set(false);
        });
    };

    let mut select_repo = move |repo_id: String| {
        action_error.set(None);
        selected_repo.set(Some(repo_id.clone()));
        loading_files.set(true);
        repo_files.set(Vec::new());
        spawn(async move {
            match call(Command::ListHubModelFiles { repo_id }).await {
                Ok(Reply::HubFiles(files)) => repo_files.set(files),
                Ok(_) => {}
                Err(report) => action_error.set(Some(report)),
            }
            loading_files.set(false);
        });
    };

    rsx! {
        Stack {
            Cluster {
                Field { label: rsx! { "Search Hugging Face GGUF repositories" },
                    Input {
                        value: ReadSignal::from(query),
                        placeholder: "Search models (e.g. architecture, size, or org/repo)",
                        oninput: move |v| query.set(v),
                    }
                }
                Button {
                    variant: ButtonVariant::Primary,
                    busy: searching(),
                    availability: Availability::enabled_when(!query().trim().is_empty()),
                    onclick: move |_| do_search(),
                    "Search Hub"
                }
            }

            if let Some(repo_id) = selected_repo() {
                Card {
                    CardHeader {
                        Cluster { justify: ClusterJustify::Between,
                            CardTitle { "{repo_id}" }
                            Button {
                                variant: ButtonVariant::Ghost,
                                onclick: move |_| {
                                    selected_repo.set(None);
                                    repo_files.set(Vec::new());
                                },
                                "Back to results"
                            }
                        }
                    }
                    CardBody {
                        if loading_files() {
                            Text { tag: HtmlTag::P, tone: TextTone::Muted, role: "status",
                                "Loading GGUF quantizations…"
                            }
                        } else if repo_files.read().is_empty() {
                            Text { tag: HtmlTag::P, tone: TextTone::Muted,
                                "No .gguf files found in this repository."
                            }
                        } else {
                            for file in repo_files.read().iter() {
                                {
                                    let file_path = file.path.clone();
                                    let repo = repo_id.clone();
                                    let is_queueing = queueing().as_deref() == Some(file_path.as_str());
                                    rsx! {
                                        div { key: "{file_path}", class: "a206-joshua-row",
                                            Stack { gap: StackGap::S1,
                                                Cluster {
                                                    strong { "{file.path}" }
                                                    if let Some(ref q) = file.quantization {
                                                        Badge { tone: BadgeTone::Info, "{q}" }
                                                    }
                                                    if file.sha256.is_some() {
                                                        Badge { tone: BadgeTone::Success, "SHA-256 verified" }
                                                    } else {
                                                        Badge { tone: BadgeTone::Warning, "No SHA-256" }
                                                    }
                                                }
                                                Text { tag: HtmlTag::Span, tone: TextTone::Muted,
                                                    "{format_bytes(file.size_bytes)}"
                                                }
                                            }
                                            Button {
                                                variant: ButtonVariant::Primary,
                                                busy: is_queueing,
                                                availability: Availability::enabled_when(queueing().is_none() && file.sha256.is_some()),
                                                onclick: move |_| {
                                                    let path = file_path.clone();
                                                    let repo = repo.clone();
                                                    queueing.set(Some(path.clone()));
                                                    action_error.set(None);
                                                    spawn(async move {
                                                        match call(Command::DownloadHubModel {
                                                            instance_id,
                                                            repo_id: repo,
                                                            file_path: path,
                                                        })
                                                        .await
                                                        {
                                                            Ok(Reply::Download(_)) => onstarted_download.call(()),
                                                            Ok(_) => {}
                                                            Err(report) => action_error.set(Some(report)),
                                                        }
                                                        queueing.set(None);
                                                    });
                                                },
                                                "Download to {instance_name}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if !results.read().is_empty() {
                Card {
                    CardBody {
                        for repo in results.read().iter() {
                            {
                                let repo_id = repo.repo_id.clone();
                                rsx! {
                                    div { key: "{repo_id}", class: "a206-joshua-row",
                                        Stack { gap: StackGap::S1,
                                            strong { "{repo.repo_id}" }
                                            Cluster {
                                                Text { tag: HtmlTag::Span, tone: TextTone::Muted,
                                                    "{format_count(repo.downloads)} downloads"
                                                }
                                                Text { tag: HtmlTag::Span, tone: TextTone::Muted,
                                                    "{format_count(repo.likes)} likes"
                                                }
                                            }
                                        }
                                        Button {
                                            variant: ButtonVariant::Secondary,
                                            onclick: move |_| select_repo(repo_id.clone()),
                                            "Inspect quantizations"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if !searching() {
                EmptyState {
                    compact: true,
                    title: rsx! { "Browse GGUF models on Hugging Face" },
                    body: rsx! { "Search for any GGUF model repository, inspect its quantizations and file sizes, and download verified files straight into this instance's model directory." }
                }
            }
        }
    }
}

#[component]
fn DeployTab(
    instance: JoshuaInstanceState,
    busy: Signal<bool>,
    oncommand: EventHandler<Command>,
    onedit: EventHandler<InstanceDraft>,
) -> Element {
    let id = instance.config.id;
    let installed = instance.installed_version.is_some();
    let installed_build = match &instance.built_backends() {
        Some(backends) if backends.is_empty() => "CPU only".to_owned(),
        Some(backends) => format!("{} ({})", backend_names(backends), build_flags(backends)),
        None => "unknown (not built by Agent 206)".to_owned(),
    };
    let recommended = match wanted_backends(&instance.config, instance.host_backends.as_ref()) {
        Some(wanted) if wanted.is_empty() => format!("CPU only ({})", build_flags(&[])),
        Some(wanted) => format!(
            "{} ({}){}",
            backend_names(&wanted),
            build_flags(&wanted),
            if instance.config.build_backends.is_some() {
                ", chosen"
            } else {
                ", detected on this host"
            }
        ),
        None => "click Detect binary to check this host's GPUs".to_owned(),
    };
    let missing_toolkit = instance
        .host_backends
        .as_ref()
        .filter(|host| !host.missing_toolkit.is_empty())
        .map(|host| backend_names(&host.missing_toolkit));
    let rebuild = rebuild_reason(&instance);
    let commit_line = match (&instance.installed_commit, &instance.latest_commit) {
        (Some(installed), Some(latest)) if instance.behind_latest() => {
            format!(
                "{} (newest is {})",
                short_commit(installed),
                short_commit(latest)
            )
        }
        (Some(installed), Some(_)) => format!("{} (newest)", short_commit(installed)),
        (Some(installed), None) => {
            format!("{} (could not check the newest)", short_commit(installed))
        }
        (None, _) => "unknown".to_owned(),
    };
    let mut force_install = use_signal(|| true);
    let force_checked = use_memo(move || CheckState::from(force_install()));

    let run_cmd = move |cmd: Command| oncommand.call(cmd);

    rsx! {
        Stack {
            if instance.config.embedded {
                Card {
                    CardHeader { CardTitle { "Embedded engine" } }
                    CardBody {
                        Stack { gap: StackGap::S2,
                            Text { "Joshua runs as a library inside the gateway process from this build of Agent 206: there is no joshua binary to install, detect or update." }
                            Text { tone: TextTone::Muted, "Models from the configured directory and their context windows are managed on the Models tab. The embedded engine has every Joshua feature that needs only a Rust toolchain (Vulkan, and Metal on macOS); CUDA, OpenCL and SYCL need Agent 206 built with them. Edit the instance to see its serve options and compile features." }
                            if !instance.run_state.is_running() && !matches!(instance.run_state, JoshuaRunState::Starting) {
                                Cluster {
                                    Button {
                                        variant: ButtonVariant::Primary,
                                        busy: busy(),
                                        availability: Availability::enabled_when(!busy()),
                                        onclick: move |_| run_cmd(Command::StartJoshuaInstance { id }),
                                        "Start engine"
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                Card {
                    CardHeader { CardTitle { "Engine binary" } }
                    CardBody {
                        Stack { gap: StackGap::S2,
                            Cluster {
                                Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Installed version:" }
                                strong {
                                    "{instance.installed_version.as_deref().unwrap_or(\"Not detected\")}"
                                }
                            }
                            if let Some(ref path) = instance.binary_path {
                                Cluster {
                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Binary path:" }
                                    code { "{path}" }
                                }
                            }
                            if installed {
                                Cluster {
                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Built with:" }
                                    strong { "{installed_build}" }
                                }
                            }
                            if installed {
                                Cluster {
                                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Commit:" }
                                    strong { "{commit_line}" }
                                }
                            }
                            Cluster {
                                Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Recommended build:" }
                                strong { "{recommended}" }
                            }
                            if let Some(missing) = missing_toolkit.clone() {
                                Text { tone: TextTone::Muted,
                                    "GPU found but its build toolkit is missing: {missing}. Install the toolkit (for CUDA, nvcc from the CUDA toolkit), then click Detect binary and reinstall."
                                }
                            }
                            if let Some(reason) = rebuild.clone() {
                                Alert {
                                    tone: AlertTone::Warning,
                                    title: rsx! { "Reinstall recommended" },
                                    p { "{reason}" }
                                    Cluster {
                                        Button {
                                            size: ButtonSize::Sm,
                                            variant: ButtonVariant::Primary,
                                            busy: instance.deploy_running,
                                            availability: Availability::enabled_when(
                                                !busy() && !instance.deploy_running,
                                            ),
                                            onclick: move |_| run_cmd(Command::InstallJoshua { id, update: true }),
                                            "Reinstall Joshua"
                                        }
                                    }
                                }
                            }
                            Checkbox {
                                label: rsx! { "Force reinstall (--force)" },
                                checked: ReadSignal::from(force_checked),
                                availability: Availability::enabled_when(
                                    !busy() && !instance.deploy_running,
                                ),
                                onchange: move |checked| force_install.set(checked),
                            }
                            if !instance.deploy_log.is_empty() {
                                pre { class: "a206-joshua-log",
                                    "{instance.deploy_log.join(\"\\n\")}"
                                }
                            }
                        }
                    }
                    CardFooter {
                        Cluster {
                            if installed
                                && !instance.run_state.is_running()
                                && !matches!(instance.run_state, JoshuaRunState::Starting)
                            {
                                Button {
                                    variant: ButtonVariant::Primary,
                                    busy: busy(),
                                    availability: Availability::enabled_when(
                                        !busy() && !instance.deploy_running,
                                    ),
                                    onclick: move |_| run_cmd(Command::StartJoshuaInstance { id }),
                                    "Start engine"
                                }
                            }
                            Button {
                                variant: ButtonVariant::Secondary,
                                availability: Availability::enabled_when(!busy() && !instance.deploy_running),
                                onclick: move |_| run_cmd(Command::RefreshJoshuaInstance { id }),
                                "Detect binary"
                            }
                            Button {
                                variant: if installed
                                    && !instance.run_state.is_running()
                                    && !matches!(instance.run_state, JoshuaRunState::Starting)
                                {
                                    ButtonVariant::Secondary
                                } else {
                                    ButtonVariant::Primary
                                },
                                busy: instance.deploy_running,
                                availability: Availability::enabled_when(!busy() && !instance.deploy_running),
                                onclick: move |_| run_cmd(Command::InstallJoshua { id, update: force_install() }),
                                if installed { "Reinstall / Update Joshua" } else { "Install Joshua" }
                            }
                        }
                    }
                }

            }

            Card {
                CardHeader {
                    Cluster { justify: ClusterJustify::Between,
                        CardTitle { "Configuration" }
                        Button {
                            variant: ButtonVariant::Secondary,
                            aria_haspopup: "dialog",
                            onclick: {
                                let draft = InstanceDraft::from_state(&instance);
                                move |_| onedit.call(draft.clone())
                            },
                            "Edit configuration"
                        }
                    }
                }
                CardBody {
                    DescriptionList {
                        DescriptionItem { term: rsx! { "Host" }, "{instance.config.host.summary()}" }
                        DescriptionItem {
                            term: rsx! { "Execution" },
                            if instance.config.embedded { "Embedded in the gateway process" } else { "External daemon (separate joshua process)" }
                        }
                        DescriptionItem { term: rsx! { "Local API port" }, "{instance.config.local_port}" }
                        DescriptionItem { term: rsx! { "Models directory" }, "{instance.config.models_dir}" }
                        if let Some(expose) = &instance.config.expose {
                            DescriptionItem {
                                term: rsx! { "Outside tools" },
                                match (&instance.exposed, instance.run_state.is_running()) {
                                    (Some(exposed), true) => rsx! { "{exposed.url} (key: {expose.credential})" },
                                    _ => rsx! { "{expose.listen} when running (key: {expose.credential})" },
                                }
                            }
                            if let (Some(fingerprint), true) = (
                                instance.exposed.as_ref().and_then(|e| e.fingerprint.as_ref()),
                                instance.run_state.is_running(),
                            ) {
                                DescriptionItem { term: rsx! { "Certificate SHA-256" }, "{fingerprint}" }
                            }
                        }
                        DescriptionItem {
                            term: rsx! { "Auto-register chat provider" },
                            if instance.config.auto_register_provider { "Enabled" } else { "Disabled" }
                        }
                        if let Some(ref cred) = instance.config.credential {
                            DescriptionItem { term: rsx! { "API token (vault credential)" }, "{cred}" }
                        }
                        if let Some(ref device) = instance.config.options.device {
                            DescriptionItem { term: rsx! { "Device" }, "{device}" }
                        }
                        match instance.config.options.n_ctx.filter(|v| *v > 0) {
                            Some(n_ctx) => rsx! { DescriptionItem { term: rsx! { "Default context window (--n-ctx)" }, "{n_ctx}" } },
                            None => rsx! { DescriptionItem { term: rsx! { "Default context window (--n-ctx)" }, "{DEFAULT_JOSHUA_N_CTX} (default)" } },
                        }
                        match instance.config.options.expert_placement.as_deref() {
                            Some(placement) => rsx! { DescriptionItem { term: rsx! { "Expert placement (--expert-placement)" }, "{placement}" } },
                            None => rsx! { DescriptionItem { term: rsx! { "Expert placement (--expert-placement)" }, "{DEFAULT_JOSHUA_EXPERT_PLACEMENT} (default)" } },
                        }
                        DescriptionItem { term: rsx! { "GPU backends (build)" }, "{build_summary(&instance.config, instance.host_backends.as_ref())}" }
                        if let Some(ref parser) = instance.config.options.tool_call_parser {
                            DescriptionItem { term: rsx! { "Tool-call parser" }, "{parser}" }
                        }
                        if !instance.config.options.workers.is_empty() {
                            DescriptionItem { term: rsx! { "Workers" }, "{instance.config.options.workers.join(\", \")}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn InstanceFormDialog(
    initial: InstanceDraft,
    mut action_error: Signal<Option<ErrorReport>>,
    onclose: EventHandler<()>,
    onsaved: EventHandler<Id>,
) -> Element {
    let state = try_consume_context::<State>();
    let is_edit = initial.id.is_some();
    let existing_id = initial.id;
    let mut name_sig = use_signal(|| initial.name);
    let mut host_mode = use_signal(|| {
        if initial.is_ssh {
            "ssh".to_owned()
        } else {
            "local".to_owned()
        }
    });
    let mut exec_mode = use_signal(|| {
        if initial.embedded {
            "embedded".to_owned()
        } else {
            "daemon".to_owned()
        }
    });
    let mut ssh_endpoint = use_signal(|| initial.ssh_endpoint);
    let mut remote_port = use_signal(|| initial.remote_port);
    let mut local_port = use_signal(|| initial.local_port);
    let mut models_dir = use_signal(|| initial.models_dir);
    let mut device = use_signal(|| initial.device);
    let mut n_ctx = use_signal(|| initial.n_ctx);
    let mut expert_placement = use_signal(|| initial.expert_placement);
    let mut tool_call_parser = use_signal(|| initial.tool_call_parser);
    let mut workers = use_signal(|| initial.workers);
    let flags = use_signal(|| initial.flags.clone());
    let exposure = use_exposure_fields(initial.expose.as_ref());
    let catalog = use_resource(|| async {
        match call(Command::JoshuaOptions).await {
            Ok(Reply::JoshuaOptions(catalog)) => Ok(*catalog),
            Ok(_) => Err(ErrorReport::new(
                ErrorKind::Protocol,
                "Unexpected Joshua options response",
            )),
            Err(report) => Err(report),
        }
    });
    let mut credential = use_signal(|| initial.credential);
    let mut auto_register = use_signal(|| initial.auto_register_provider);
    let host_backends = initial.host_backends.clone();
    let mut choose_backends = use_signal(|| initial.build_backends.is_some());
    let chosen_backends = use_signal(|| {
        initial.build_backends.clone().unwrap_or_else(|| {
            initial
                .host_backends
                .as_ref()
                .map(JoshuaHostBackends::recommended)
                .unwrap_or_default()
        })
    });
    let choose_backends_state = use_memo(move || CheckState::from(choose_backends()));
    let mut start_after_save = use_signal(|| !is_edit);
    let mut problem = use_signal(|| None::<FormProblem>);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut saving = use_signal(|| false);

    let submit = move |_| {
        if saving() {
            return;
        }
        let draft = InstanceDraft {
            id: existing_id,
            name: name_sig(),
            is_ssh: host_mode() == "ssh",
            embedded: exec_mode() == "embedded",
            ssh_endpoint: ssh_endpoint(),
            remote_port: remote_port(),
            local_port: local_port(),
            models_dir: models_dir(),
            device: device(),
            n_ctx: n_ctx(),
            expert_placement: expert_placement(),
            tool_call_parser: tool_call_parser(),
            workers: workers(),
            flags: flags.cloned(),
            credential: credential(),
            auto_register_provider: auto_register(),
            build_backends: choose_backends().then(|| chosen_backends.cloned()),
            host_backends: None,
            expose: exposure.value(),
        };
        match draft.validate() {
            Err(found) => problem.set(Some(found)),
            Ok(config) => {
                let id = config.id;
                let should_start = !is_edit && start_after_save();
                problem.set(None);
                failure.set(None);
                action_error.set(None);
                saving.set(true);
                spawn(async move {
                    match call(Command::SaveJoshuaInstance { config }).await {
                        Ok(_) => {
                            if should_start
                                && let Err(report) = call(Command::StartJoshuaInstance { id }).await
                            {
                                action_error.set(Some(report));
                            }
                            if let Some(state) = state {
                                crate::refresh(state).await;
                            }
                            onsaved.call(id);
                        }
                        Err(report) => failure.set(Some(report)),
                    }
                    saving.set(false);
                });
            }
        }
    };

    let host_options = vec![
        SelectChoice::new("local", "Local host"),
        SelectChoice::new("ssh", "Remote host over SSH"),
    ];
    let device_options: Vec<SelectChoice> = DEVICE_CHOICES
        .iter()
        .map(|(val, label)| SelectChoice::new(*val, *label))
        .collect();
    let expert_placement_options: Vec<SelectChoice> = EXPERT_PLACEMENT_CHOICES
        .iter()
        .map(|(val, label)| SelectChoice::new(*val, *label))
        .collect();
    let host_mode_opt = use_memo(move || Some(host_mode()));
    let device_opt = use_memo(move || Some(device()));
    let expert_placement_opt = use_memo(move || Some(expert_placement()));
    let auto_register_state = use_memo(move || CheckState::from(auto_register()));
    let start_after_save_state = use_memo(move || CheckState::from(start_after_save()));
    let exec_mode_opt = use_memo(move || Some(exec_mode()));
    let exec_options = vec![
        SelectChoice::new("daemon", "External daemon (separate joshua process)"),
        SelectChoice::new(
            "embedded",
            "Embedded in the gateway process (library, same async runtime)",
        ),
    ];

    rsx! {
        Dialog {
            open: true,
            onclose: move |_| if !saving() { onclose.call(()) },
            size: DialogSize::Md,
            scrollable: true,
            title: rsx! { if is_edit { "Edit Joshua instance" } else { "Add Joshua instance" } },
            description: rsx! { "Joshua serves every GGUF model in the configured directory over an OpenAI-compatible API." },
            footer: rsx! {
                Button {
                    variant: ButtonVariant::Ghost,
                    availability: Availability::enabled_when(!saving()),
                    onclick: move |_| onclose.call(()),
                    "Cancel"
                }
                Button {
                    variant: ButtonVariant::Primary,
                    busy: saving(),
                    onclick: submit,
                    if is_edit {
                        "Save changes"
                    } else if start_after_save() {
                        "Save and start"
                    } else {
                        "Save instance"
                    }
                }
            },
            Stack {
                Field {
                    label: rsx! { "Instance name" },
                    error: (problem() == Some(FormProblem::Name)).then(|| rsx! { "Enter a name for this instance." }),
                    Input {
                        value: ReadSignal::from(name_sig),
                        invalid: problem() == Some(FormProblem::Name),
                        oninput: move |v| { name_sig.set(v); problem.set(None); },
                    }
                }
                Field { label: rsx! { "Host" },
                    Select {
                        label: name!("Joshua host type"),
                        value: ReadSignal::from(host_mode_opt),
                        options: host_options,
                        onchange: move |v| {
                            if v == "ssh" {
                                exec_mode.set("daemon".to_owned());
                            }
                            host_mode.set(v);
                            problem.set(None);
                        },
                    }
                }
                if host_mode() != "ssh" {
                    Field {
                        label: rsx! { "Execution" },
                        hint: rsx! { "External daemon: the gateway spawns joshua as its own process on this host. Embedded: the joshua library built into Agent 206 runs inside the gateway process on the same async runtime, so there is no joshua executable, no vault-credentialed token and no distributed workers. Both get the same serve options." },
                        error: match problem() {
                            Some(FormProblem::EmbeddedCredential) => Some(rsx! { "An embedded instance cannot use a vault-credentialed API token. Clear the credential or use an external daemon." }),
                            Some(FormProblem::EmbeddedWorkers) => Some(rsx! { "An embedded instance does not support distributed workers. Clear the workers or use an external daemon." }),
                            Some(FormProblem::Exposure) if exec_mode() != "embedded" => Some(rsx! { "Only an embedded instance can be served to outside tools. Switch it off under Serve to outside tools, or run the engine embedded." }),
                            _ => None,
                        },
                        Select {
                            label: name!("Joshua execution mode"),
                            value: ReadSignal::from(exec_mode_opt),
                            options: exec_options,
                            onchange: move |v| {
                                exec_mode.set(v);
                                problem.set(None);
                            },
                        }
                    }
                }
                if host_mode() == "ssh" {
                    Field {
                        label: rsx! { "SSH endpoint" },
                        hint: rsx! { "Host-verified SSH destination, e.g. ssh://user@gpu-box" },
                        error: (problem() == Some(FormProblem::SshEndpoint)).then(|| rsx! { "Enter an SSH destination." }),
                        Input {
                            value: ReadSignal::from(ssh_endpoint),
                            invalid: problem() == Some(FormProblem::SshEndpoint),
                            placeholder: "ssh://user@host",
                            oninput: move |v| { ssh_endpoint.set(v); problem.set(None); },
                        }
                    }
                    Field {
                        label: rsx! { "Remote API port" },
                        error: (problem() == Some(FormProblem::RemotePort)).then(|| rsx! { "Enter a port from 1025 to 65535." }),
                        Input {
                            value: ReadSignal::from(remote_port),
                            invalid: problem() == Some(FormProblem::RemotePort),
                            r#type: InputType::Number,
                            oninput: move |v| { remote_port.set(v); problem.set(None); },
                        }
                    }
                }
                Field {
                    label: rsx! { "Local API port" },
                    hint: rsx! { "Loopback port on the gateway host (forwarded via SSH when remote)." },
                    error: (problem() == Some(FormProblem::LocalPort)).then(|| rsx! { "Enter a port from 1025 to 65535." }),
                    Input {
                        value: ReadSignal::from(local_port),
                        invalid: problem() == Some(FormProblem::LocalPort),
                        r#type: InputType::Number,
                        oninput: move |v| { local_port.set(v); problem.set(None); },
                    }
                }
                Field {
                    label: rsx! { "Models directory" },
                    hint: rsx! { "Directory of GGUF files served by --model-dir (default ~/models)." },
                    error: (problem() == Some(FormProblem::ModelsDir)).then(|| rsx! { "Enter a valid directory path without '..'." }),
                    Input {
                        value: ReadSignal::from(models_dir),
                        invalid: problem() == Some(FormProblem::ModelsDir),
                        oninput: move |v| { models_dir.set(v); problem.set(None); },
                    }
                }
                Field {
                    label: rsx! { "Vault credential (API token)" },
                    hint: rsx! { "Optional vault credential name for Joshua servers using --api-key / JOSHUA_API_KEY. Bind it to http://127.0.0.1:<port> in Security." },
                    Input {
                        value: ReadSignal::from(credential),
                        placeholder: "Optional vault credential name",
                        oninput: move |v| credential.set(v),
                    }
                }
                Checkbox {
                    label: rsx! { "Register automatically as a chat provider when running" },
                    checked: ReadSignal::from(auto_register_state),
                    onchange: move |v: bool| auto_register.set(v),
                }
                if !is_edit {
                    Checkbox {
                        label: rsx! { "Start engine immediately after saving" },
                        checked: ReadSignal::from(start_after_save_state),
                        onchange: move |v: bool| start_after_save.set(v),
                    }
                }
                Disclosure {
                    summary: rsx! { "GPU backends" },
                    hint: rsx! { "Which accelerators install and update build into joshua" },
                    Stack {
                        match &host_backends {
                            Some(found) => rsx! {
                                Text { "Found on this host: {backend_names(&found.ready)}." }
                                Text { "Recommended: {recommended_line(found)}." }
                                if !found.missing_toolkit.is_empty() {
                                    Text { "GPU found but its build toolkit is missing: {backend_names(&found.missing_toolkit)}. Install the toolkit (for CUDA, nvcc from the CUDA toolkit) to build it." }
                                }
                            },
                            None => rsx! { Text { "Refresh the instance to check this host's GPUs." } },
                        }
                        Checkbox {
                            label: rsx! { "Choose backends myself" },
                            checked: ReadSignal::from(choose_backends_state),
                            onchange: move |v: bool| choose_backends.set(v),
                        }
                        if choose_backends() {
                            for backend in JoshuaBackend::ALL {
                                BackendChoice { key: "{backend.feature()}", backend, selected: chosen_backends }
                            }
                            Text { "Builds with {build_flags(&chosen_backends.read())}. Leave every box empty to build for CPU only. Changes apply on the next install or update." }
                        } else {
                            Text { "Automatic: builds the supported backends found when installing (CUDA, Metal), else CPU only." }
                        }
                    }
                }
                Disclosure {
                    summary: rsx! { "Engine launch options" },
                    hint: rsx! { "Device, context window, expert placement, tool parser, and distributed workers" },
                    Stack {
                        Field { label: rsx! { "Compute device" },
                            Select {
                                label: name!("Joshua compute device"),
                                value: ReadSignal::from(device_opt),
                                options: device_options,
                                onchange: move |v| device.set(v),
                            }
                        }
                        Field {
                            label: rsx! { "Expert placement (--expert-placement)" },
                            hint: rsx! { "Where a MoE model's routed experts run on a GPU. Host (the default) keeps them in RAM so a model larger than VRAM runs with only the dense layers on the GPU; Device uploads the whole model; Auto picks Device only when it fits." },
                            Select {
                                label: name!("Joshua expert placement"),
                                value: ReadSignal::from(expert_placement_opt),
                                options: expert_placement_options,
                                onchange: move |v| expert_placement.set(v),
                            }
                        }
                        Field {
                            label: rsx! { "Default context window (--n-ctx)" },
                            hint: rsx! { "Optional; empty starts the instance with {DEFAULT_JOSHUA_N_CTX} tokens. Models loaded with an explicit context window from the Models tab override it." },
                            error: (problem() == Some(FormProblem::ContextLength)).then(|| rsx! { "Enter a positive integer." }),
                            Input {
                                value: ReadSignal::from(n_ctx),
                                invalid: problem() == Some(FormProblem::ContextLength),
                                r#type: InputType::Number,
                                oninput: move |v| { n_ctx.set(v); problem.set(None); },
                            }
                        }
                        Field {
                            label: rsx! { "Tool-call parser (--tool-call-parser)" },
                            hint: rsx! { "Optional parser override." },
                            Input {
                                value: ReadSignal::from(tool_call_parser),
                                oninput: move |v| tool_call_parser.set(v),
                            }
                        }
                        Field {
                            label: rsx! { "Distributed workers (--worker)" },
                            hint: rsx! { "Optional comma-separated host:port addresses." },
                            Input {
                                value: ReadSignal::from(workers),
                                placeholder: "10.0.0.2:9000, 10.0.0.3:9000",
                                oninput: move |v| workers.set(v),
                            }
                        }
                    }
                }
                match catalog.read().clone() {
                    None => rsx! { Text { tone: TextTone::Muted, "Loading Joshua's options…" } },
                    Some(Err(report)) => rsx! { ErrorNotice { report, title: "Joshua's options are unavailable".to_owned() } },
                    Some(Ok(catalog)) => rsx! {
                        JoshuaOptionSections { catalog, flags, embedded: exec_mode() == "embedded" }
                    },
                }
                ExposureSection {
                    fields: exposure,
                    embedded: exec_mode() == "embedded",
                    invalid: problem() == Some(FormProblem::Exposure),
                }
                if let Some(report) = failure() {
                    ErrorNotice { report, title: "Could not save Joshua instance".to_owned() }
                }
            }
        }
    }
}

/// Every other serve option and the compile features, from Joshua's catalog.
#[component]
fn JoshuaOptionSections(
    catalog: JoshuaOptionCatalog,
    flags: Signal<Vec<JoshuaFlag>>,
    embedded: bool,
) -> Element {
    rsx! {
        Disclosure {
            summary: rsx! { "All Joshua options" },
            hint: rsx! { "Every joshua serve option, as Joshua {catalog.version} describes it; empty uses Joshua's default" },
            Stack {
                Text { tone: TextTone::Muted, "These apply on the next start, to an embedded engine and an external joshua alike. Saving checks them: an embedded instance is checked by Joshua's own parser." }
                ServeOptions { catalog: catalog.clone(), flags, embedded }
            }
        }
        Disclosure {
            summary: rsx! { "Compile features" },
            hint: rsx! { if embedded { "What this build of Agent 206's Joshua has" } else { "What installs build into joshua" } },
            JoshuaFeatures { catalog, embedded }
        }
    }
}

#[component]
pub(crate) fn Joshua() -> Element {
    rsx! {
        PageFrame {
            icon: IconName::Terminal,
            title: "Joshua",
            description: "Manage local and SSH Joshua engines, browse and download GGUF models, and serve model directories as providers.",
            JoshuaContent {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_draft_validation_checks_required_fields_and_ports() {
        let mut draft = InstanceDraft::local_preset(8331);
        assert!(draft.validate().is_ok());

        draft.name = "  ".into();
        assert_eq!(draft.validate(), Err(FormProblem::Name));
        draft.name = "Workstation".into();

        draft.local_port = "1024".into();
        assert_eq!(draft.validate(), Err(FormProblem::LocalPort));
        draft.local_port = "8331".into();

        draft.models_dir = "~/models/../etc".into();
        assert_eq!(draft.validate(), Err(FormProblem::ModelsDir));
        draft.models_dir = "~/models".into();

        draft.is_ssh = true;
        assert_eq!(draft.validate(), Err(FormProblem::SshEndpoint));
        draft.ssh_endpoint = "ssh://me@gpu-box".into();
        draft.remote_port = "80".into();
        assert_eq!(draft.validate(), Err(FormProblem::RemotePort));
        draft.remote_port = "8331".into();

        let cfg = draft.validate().unwrap();
        assert!(matches!(
            cfg.host,
            JoshuaHost::Ssh {
                remote_port: 8331,
                ..
            }
        ));
    }

    #[test]
    fn an_embedded_draft_is_local_only_and_carries_no_token_or_workers() {
        let mut draft = InstanceDraft::local_preset(8331);
        assert!(!draft.validate().unwrap().embedded, "process by default");
        draft.embedded = true;
        let config = draft.validate().unwrap();
        assert!(config.embedded);
        assert!(InstanceDraft::from_config(&config).embedded);

        // Remote hosts cannot embed the engine in this gateway process.
        draft.is_ssh = true;
        draft.ssh_endpoint = "ssh://me@gpu-box".into();
        assert_eq!(draft.validate(), Err(FormProblem::EmbeddedHost));
        draft.is_ssh = false;

        // A vault-credentialed token cannot be handed to an in-process server.
        draft.credential = "joshua-token".into();
        assert_eq!(draft.validate(), Err(FormProblem::EmbeddedCredential));
        draft.credential.clear();

        // Distributed workers belong to a spawned server.
        draft.workers = "10.0.0.2:9000".into();
        assert_eq!(draft.validate(), Err(FormProblem::EmbeddedWorkers));
        draft.workers.clear();
        assert!(draft.validate().is_ok());
    }

    #[test]
    fn instance_draft_passes_expert_placement() {
        let mut draft = InstanceDraft::local_preset(8331);
        assert_eq!(
            draft
                .validate()
                .unwrap()
                .options
                .expert_placement
                .as_deref(),
            Some("host")
        );
        draft.expert_placement = " auto ".into();
        assert_eq!(
            draft
                .validate()
                .unwrap()
                .options
                .expert_placement
                .as_deref(),
            Some("auto")
        );
        draft.expert_placement = "host".into();
        let config = draft.validate().unwrap();
        assert_eq!(config.options.expert_placement.as_deref(), Some("host"));
        assert_eq!(InstanceDraft::from_config(&config).expert_placement, "host");
        // Aliases the CLI stores verbatim open on the option they mean, so
        // tabbing past the picker keeps them.
        for (stored, shown) in [
            ("gpu", "device"),
            (" vram ", "device"),
            ("cpu", "host"),
            ("ram", "host"),
        ] {
            let mut config = config.clone();
            config.options.expert_placement = Some(stored.into());
            assert_eq!(InstanceDraft::from_config(&config).expert_placement, shown);
        }
        let mut config = config;
        config.options.expert_placement = None;
        assert_eq!(InstanceDraft::from_config(&config).expert_placement, "host");
    }

    #[test]
    fn joshua_content_renders_without_h1_and_shows_empty_state_actions() {
        use crate::overlays::{DialogBusy, Open, Overlays, SettingsSection};
        use crate::route::tests::Live;

        #[component]
        fn Host() -> Element {
            let busy = DialogBusy::new();
            let _overlays = use_context_provider(|| {
                Overlays::new(
                    Open {
                        appearance: Signal::new(false),
                        settings: Signal::new(Some(SettingsSection::Joshua)),
                        pending: Signal::new(None),
                        busy,
                    },
                    Signal::new(false),
                    busy,
                    Signal::new(false),
                    crate::tasks::Tasks::new(),
                    crate::conversation::Details {
                        open: Signal::new(None),
                        expanded: Signal::new(false),
                    },
                )
            });
            rsx! {
                JoshuaContent {}
            }
        }

        let live = Live::page(crate::state::empty_snapshot(), || rsx! { Host {} });
        let html = live.html();
        assert!(!html.contains("<h1"), "JoshuaContent must not render h1");
        assert!(html.contains("joshua-add-local"));
        assert!(html.contains("joshua-add-ssh"));
    }

    #[test]
    fn a_build_without_the_wanted_backends_asks_for_a_reinstall() {
        use a206_core::{JoshuaHost, JoshuaInstanceConfig, JoshuaInstanceState};
        let mut instance = JoshuaInstanceState::new(JoshuaInstanceConfig {
            id: uuid::Uuid::new_v4(),
            name: "Local".into(),
            host: JoshuaHost::Local,
            embedded: false,
            local_port: 18080,
            models_dir: "~/models".into(),
            auto_register_provider: true,
            build_backends: None,
            expose: None,
            options: Default::default(),
            credential: None,
        });
        instance.host_backends = Some(JoshuaHostBackends {
            ready: vec![JoshuaBackend::Cuda, JoshuaBackend::Vulkan],
            missing_toolkit: Vec::new(),
        });
        // Nothing installed: nothing to rebuild.
        assert_eq!(rebuild_reason(&instance), None);

        instance.installed_version = Some("joshua 0.1.0".into());
        instance.installed_backends = Some(Vec::new());
        let reason = rebuild_reason(&instance).expect("a CPU build on a CUDA host");
        assert!(
            reason.contains("CPU only") && reason.contains("--features cuda"),
            "{reason}"
        );

        instance.installed_backends = Some(vec![JoshuaBackend::Cuda]);
        assert_eq!(
            rebuild_reason(&instance),
            None,
            "matches the recommendation"
        );

        instance.config.build_backends = Some(vec![JoshuaBackend::Cuda, JoshuaBackend::Vulkan]);
        let reason = rebuild_reason(&instance).expect("the chosen set changed");
        assert!(
            reason.contains("--features cuda,distributed,tls,vulkan"),
            "{reason}"
        );

        // Another instance's CUDA+Vulkan build on this account serves as is.
        instance.installed_backends = None;
        instance.binary_path = Some("/home/u/.cargo/joshua-builds/cuda-vulkan/bin/joshua".into());
        assert_eq!(rebuild_reason(&instance), None, "a matching shared build");

        instance.binary_path = Some("/home/u/.cargo/bin/joshua".into());
        let reason = rebuild_reason(&instance).expect("built elsewhere");
        assert!(reason.contains("not built by Agent 206"), "{reason}");

        instance.config.build_backends = Some(Vec::new());
        assert_eq!(
            rebuild_reason(&instance),
            None,
            "CPU wanted: any build serves"
        );

        // An older commit asks for a reinstall whatever the backends.
        instance.installed_commit = Some("1111111aaaa".into());
        instance.latest_commit = Some("2222222bbbb".into());
        let reason = rebuild_reason(&instance).expect("behind the newest commit");
        assert!(
            reason.contains("1111111") && reason.contains("2222222"),
            "{reason}"
        );
        instance.latest_commit = Some("1111111aaaa".into());
        assert_eq!(rebuild_reason(&instance), None, "up to date");
    }

    #[test]
    fn deploy_tab_shows_the_recommended_build_and_a_reinstall() {
        use a206_core::{JoshuaHost, JoshuaInstanceConfig, JoshuaInstanceState};

        #[component]
        fn Host() -> Element {
            let mut instance = JoshuaInstanceState::new(JoshuaInstanceConfig {
                id: uuid::Uuid::new_v4(),
                name: "Local".into(),
                host: JoshuaHost::Local,
                embedded: false,
                local_port: 18080,
                models_dir: "~/models".into(),
                auto_register_provider: true,
                build_backends: None,
                expose: None,
                options: Default::default(),
                credential: None,
            });
            instance.installed_version = Some("joshua 0.1.0".into());
            instance.installed_backends = Some(Vec::new());
            instance.host_backends = Some(JoshuaHostBackends {
                ready: vec![JoshuaBackend::Cuda],
                missing_toolkit: Vec::new(),
            });
            let busy = use_signal(|| false);
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    DeployTab {
                        instance,
                        busy,
                        oncommand: |_| {},
                        onedit: |_| {},
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(Host);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Recommended build:"), "{html}");
        assert!(html.contains("--features cuda"));
        assert!(html.contains("Reinstall recommended"));
        assert!(html.contains("Reinstall Joshua"));
    }

    #[test]
    fn deploy_tab_defaults_force_reinstall_on() {
        use a206_core::{JoshuaHost, JoshuaInstanceConfig, JoshuaInstanceState};

        #[component]
        fn Host() -> Element {
            let instance = JoshuaInstanceState::new(JoshuaInstanceConfig {
                id: uuid::Uuid::new_v4(),
                name: "Local".into(),
                host: JoshuaHost::Local,
                embedded: false,
                local_port: 18080,
                models_dir: "~/models".into(),
                auto_register_provider: true,
                build_backends: None,
                expose: None,
                options: Default::default(),
                credential: None,
            });
            let busy = use_signal(|| false);
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    DeployTab {
                        instance,
                        busy,
                        oncommand: |_| {},
                        onedit: |_| {},
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(Host);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Force reinstall (--force)"));
        assert!(html.contains("checked=\"true\"") || html.contains("checked"));
        assert!(!html.contains("Start engine"));
    }

    #[test]
    fn deploy_tab_offers_start_engine_when_installed_and_stopped() {
        use a206_core::{JoshuaHost, JoshuaInstanceConfig, JoshuaInstanceState};

        #[component]
        fn Host() -> Element {
            let mut instance = JoshuaInstanceState::new(JoshuaInstanceConfig {
                id: uuid::Uuid::new_v4(),
                name: "Local".into(),
                host: JoshuaHost::Local,
                embedded: false,
                local_port: 18080,
                models_dir: "~/models".into(),
                auto_register_provider: true,
                build_backends: None,
                expose: None,
                options: Default::default(),
                credential: None,
            });
            instance.installed_version = Some("joshua 0.1.0".into());
            let busy = use_signal(|| false);
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    DeployTab {
                        instance,
                        busy,
                        oncommand: |_| {},
                        onedit: |_| {},
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(Host);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Start engine"));
    }

    #[test]
    fn load_context_window_accepts_empty_or_positive_values() {
        assert_eq!(parse_load_context_window("  "), Ok(None));
        assert_eq!(parse_load_context_window("16384"), Ok(Some(16384)));
        assert_eq!(parse_load_context_window(" 32768 "), Ok(Some(32768)));
        for invalid in ["0", "-1", "many", "1.5"] {
            assert_eq!(
                parse_load_context_window(invalid),
                Err("Enter a positive integer."),
                "{invalid}"
            );
        }
    }

    #[test]
    fn load_model_dialog_shows_the_context_window_and_trained_limit() {
        #[component]
        fn Host() -> Element {
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    LoadModelDialog {
                        instance_id: uuid::Uuid::new_v4(),
                        model: JoshuaModelInfo {
                            id: "model".into(),
                            path: None,
                            size_bytes: None,
                            quantization: None,
                            loaded: false,
                            n_ctx: Some(64),
                            max_context_length: Some(512),
                            backend: None,
                            in_flight: None,
                            max_concurrency: None,
                        },
                        default_n_ctx: DEFAULT_JOSHUA_N_CTX,
                        onclose: |_| {},
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(Host);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Context window (n_ctx)"), "{html}");
        assert!(html.contains("16384"), "{html}");
        assert!(html.contains("512"), "{html}");
        assert!(html.contains("Load model"), "{html}");
    }

    #[test]
    fn add_instance_dialog_defaults_to_save_and_start() {
        #[component]
        fn Host() -> Element {
            let action_error = use_signal(|| None);
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    InstanceFormDialog {
                        initial: InstanceDraft::local_preset(8331),
                        action_error,
                        onclose: |_| {},
                        onsaved: |_| {},
                    }
                }
            }
        }

        let mut dom = VirtualDom::new(Host);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Save and start"));
        assert!(html.contains("Start engine immediately after saving"));
        assert!(html.contains("Expert placement"), "{html}");
    }

    #[test]
    fn option_sections_show_every_catalog_option_and_the_build_features() {
        use a206_core::{JoshuaChoice, JoshuaFeature, JoshuaOptionSpec, JoshuaValueKind};
        fn option(name: &str, heading: &str, kind: JoshuaValueKind) -> JoshuaOptionSpec {
            JoshuaOptionSpec {
                name: name.to_owned(),
                heading: Some(heading.to_owned()),
                help: format!("Help for {name}"),
                long_help: None,
                kind,
                values_per_use: 1,
                repeatable: false,
                delimiter: None,
                value_names: Vec::new(),
                choices: Vec::new(),
                defaults: Vec::new(),
                env: None,
                feature: None,
            }
        }
        #[component]
        fn Host(embedded: bool) -> Element {
            let mut device = option("huge-pages", "Memory", JoshuaValueKind::Value);
            device.choices = vec![JoshuaChoice {
                name: "transparent".to_owned(),
                help: None,
                feature: None,
            }];
            let catalog = JoshuaOptionCatalog {
                version: "9.9.9".to_owned(),
                features: vec![JoshuaFeature {
                    name: "vulkan".to_owned(),
                    summary: "Vulkan accelerator".to_owned(),
                    needs: None,
                    enabled: true,
                }],
                options: vec![
                    option("n-ctx", "Model", JoshuaValueKind::Value),
                    option("mmap", "Memory", JoshuaValueKind::Switch),
                    device,
                    option("temp", "Sampling defaults", JoshuaValueKind::Value),
                ],
            };
            let flags = use_signal(|| {
                vec![JoshuaFlag {
                    name: "temp".to_owned(),
                    values: vec!["0.25".to_owned()],
                }]
            });
            rsx! {
                FutureCss {
                    stylesheets: Stylesheets::Inline,
                    JoshuaOptionSections { catalog, flags, embedded }
                }
            }
        }
        for embedded in [true, false] {
            let mut dom = VirtualDom::new_with_props(Host, HostProps { embedded });
            dom.rebuild_in_place();
            let html = dioxus_ssr::render(&dom);
            for shown in [
                "All Joshua options",
                "Joshua 9.9.9",
                "--mmap",
                "--huge-pages",
                "--temp",
                "0.25",
                "Sampling defaults",
                "1 option set",
                "Compile features",
                "Vulkan accelerator",
            ] {
                assert!(html.contains(shown), "{shown} missing: {html}");
            }
            // n-ctx has a field of its own in the form.
            assert!(!html.contains("--n-ctx"), "{html}");
            assert_eq!(html.contains("built in"), embedded);
        }
    }
}
