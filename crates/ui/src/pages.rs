pub(crate) use crate::extensions::Extensions;
use crate::health::HealthChecks;
use crate::{PageBar, PageFrame, State, call, dispatch, error::ErrorNotice, route::Route};
use a206_core::{Command, DownloadState, ErrorReport, Mode, Reply, Snapshot};
use fc_dioxus::prelude::*;
use uuid::Uuid;
/// What Home shows from the snapshot. Home renders again only when one of
/// these changes, not with every reply that streams into a conversation.
#[derive(Debug, PartialEq)]
struct Summary {
    /// Approvals and questions waiting on the user.
    waiting: usize,
    /// Conversations whose reply is running.
    running: usize,
    projects: usize,
    providers: usize,
    conversations: usize,
    /// The newest conversations a person started, newest first.
    recent: Vec<Recent>,
    setup_unfinished: bool,
}

#[derive(Debug, PartialEq)]
struct Recent {
    id: Uuid,
    title: String,
    mode: &'static str,
    state: a206_core::RunState,
}

/// How many recent conversations Home lists.
const RECENT: usize = 6;

fn summary(snapshot: &Snapshot, now: u64) -> Summary {
    Summary {
        waiting: crate::inbox::count(snapshot),
        running: snapshot
            .threads
            .iter()
            .filter(|thread| thread.state == a206_core::RunState::Running)
            .count(),
        projects: snapshot.projects.len(),
        providers: snapshot.settings.providers.len(),
        conversations: snapshot.threads.len(),
        recent: snapshot
            .threads
            .iter()
            .rev()
            .filter(|thread| thread.parent.is_none())
            .take(RECENT)
            .map(|thread| Recent {
                id: thread.id,
                title: thread.title.clone(),
                mode: thread.mode.label(),
                state: thread.state.clone(),
            })
            .collect(),
        setup_unfinished: crate::welcome::unfinished(snapshot, now),
    }
}

/// Home: what needs the user, what is running, and the way back into
/// recent work.
#[component]
pub(crate) fn Overview() -> Element {
    let state = use_context::<State>();
    let now = crate::catalogs::use_catalog_clock(state);
    let summary = use_memo(move || summary(&state.data.read(), now()));
    let summary = summary.read();
    rsx! { section { class: "a206-page",
        PageBar { icon: Route::Workspace {}.icon(), title: Route::Workspace {}.label().to_string(),
            actions: rsx! {
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Primary, availability: Availability::enabled_when(state.ready()),
                    onclick: move |_| dispatch(state, Command::CreateThread { title: "New conversation".into(), mode: Mode::Chat }),
                    Icon { name: IconName::Plus, size: IconSize::Sm } "New chat" }
            }
        }
        div { class: "a206-page-scroll", div { class: "a206-page-inner",
            if summary.setup_unfinished {
                Alert { tone: AlertTone::Warning, title: rsx! { "Setup is not finished" },
                    actions: rsx! { LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Primary, href: Route::Welcome {}.to_string(), "Continue setup" Icon { name: IconName::ArrowEnd, size: IconSize::Sm } } },
                    "Some steps of the setup checklist remain."
                }
            }
            GridAuto {
                Glance { route: Route::Inbox {}, label: name!("Waiting on you"), title: "Waiting on you", count: summary.waiting,
                    note: if summary.waiting == 0 { "No approvals or questions" } else { "Approvals and questions to answer" }, urgent: summary.waiting > 0 }
                Glance { route: Route::Running {}, label: name!("Running"), title: "Running", count: summary.running,
                    note: "Responses in progress", urgent: false }
                Glance { route: Route::Projects {}, label: name!("Projects"), title: "Projects", count: summary.projects,
                    note: "Workspaces with a board and memory", urgent: false }
                Glance { route: Route::Providers {}, label: name!("Connections"), title: "Connections", count: summary.providers,
                    note: "Model providers configured", urgent: false }
            }
            Card { variant: CardVariant::Elevated,
                CardHeader { CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Sparkles, size: IconSize::Sm } "Recent conversations" } } }
                CardBody {
                    if summary.recent.is_empty() { Text { tone: TextTone::Muted, "Start a conversation to begin." } }
                    List { divided: true,
                        for thread in &summary.recent {
                            ListItem { key: "{thread.id}",
                                action: ListAction::Link(Route::Chat { id: thread.id, split: None, message: None }.to_string()),
                                leading: rsx! { Icon { name: IconName::Sparkles, size: IconSize::Sm } },
                                headline: rsx! { "{thread.title}" },
                                supporting: rsx! { "{thread.mode}" },
                                trailing: match thread.state {
                                    a206_core::RunState::Running => Some(rsx! { Badge { tone: BadgeTone::Accent, dot: true, "Running" } }),
                                    a206_core::RunState::Failed => Some(rsx! { Badge { tone: BadgeTone::Danger, dot: true, "Failed" } }),
                                    _ => None,
                                }
                            }
                        }
                    }
                }
                CardFooter { LinkButton { variant: ButtonVariant::Ghost, href: Route::Conversations {}.to_string(), "All conversations ({summary.conversations})" Icon { name: IconName::ArrowEnd, size: IconSize::Sm } } }
            }
        } }
    } }
}

/// One count on Home, linking to the page that holds what it counts.
#[component]
fn Glance(
    route: Route,
    label: AccessibleName,
    title: &'static str,
    count: usize,
    note: String,
    urgent: bool,
) -> Element {
    rsx! { Metric { label,
        status: urgent.then(|| rsx! { Badge { tone: BadgeTone::Warning, dot: true, "Needs you" } }),
        title: rsx! { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: route.icon(), size: IconSize::Sm } "{title}" } },
        value: Some(count as f64), display: count.to_string(), meta: rsx! { "{note}" },
        actions: rsx! { LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: route.to_string(), "Open {route.label()}" Icon { name: IconName::ArrowEnd, size: IconSize::Sm } } }
    } }
}
#[component]
pub(crate) fn Projects() -> Element {
    let state = use_context::<State>();
    let mut name = use_signal(String::new);
    let mut root = use_signal(String::new);
    rsx! { PageFrame { icon: IconName::Folder, title: "Projects", description: "Create a project with a workspace directory and coordinator conversation.",
        Card { CardBody { GridAuto {
            Field { label: rsx! { "Project name" }, Input { value: ReadSignal::from(name), oninput: move |v| name.set(v) } }
            Field { label: rsx! { "Workspace directory" }, Input { value: ReadSignal::from(root), oninput: move |v| root.set(v), placeholder: "Absolute path on the gateway host" } }
        } } CardFooter { Button { variant: ButtonVariant::Primary, onclick: move |_| dispatch(state, Command::CreateProject { name: name(), root: root() }), Icon { name: IconName::Plus, size: IconSize::Sm } "Create project" } } }
        GridAuto { for project in &state.data.read().projects {
            { let manager = project.manager; let project_id = project.id; rsx! { Card {
                CardHeader { CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Folder, size: IconSize::Sm } "{project.name}" } } CardSubtitle { "{project.root}" } }
                CardFooter {
                    LinkButton { variant: ButtonVariant::Secondary, href: Route::Chat { id: manager, split: None, message: None }.to_string(), Icon { name: IconName::Sparkles, size: IconSize::Sm } "Open coordinator" }
                    LinkButton { variant: ButtonVariant::Secondary, href: Route::Work { project: Some(project_id) }.to_string(), Icon { name: IconName::Check, size: IconSize::Sm } "Work board" }
                    LinkButton { variant: ButtonVariant::Ghost, href: Route::Memory { project: Some(project_id) }.to_string(), Icon { name: IconName::File, size: IconSize::Sm } "Project memory" }
                }
            } } }
        } }
    } }
}
#[component]
pub(crate) fn Downloads() -> Element {
    let state = use_context::<State>();
    let mut url = use_signal(String::new);
    let mut name = use_signal(String::new);
    let mut hash = use_signal(String::new);
    let mut models_directory = use_signal(|| false);
    rsx! { PageFrame { icon: IconName::Download, title: "Downloads", description: "Start, monitor or cancel downloads. Supply a SHA-256 hash to verify the file.",
        Card { CardBody { GridAuto {
            Field { label: rsx! { "Download URL" }, Input { value: ReadSignal::from(url), oninput: move |v| url.set(v), r#type: InputType::Url } }
            Field { label: rsx! { "Filename" }, Input { value: ReadSignal::from(name), oninput: move |v| name.set(v) } }
            Field { label: rsx! { "Expected SHA-256 (optional)" }, Input { value: ReadSignal::from(hash), oninput: move |v| hash.set(v) } }
        } Checkbox { label: rsx! { "Save in ~/models for Joshua" }, onchange: move |v| models_directory.set(v) } } CardFooter { Button { variant: ButtonVariant::Primary, onclick: move |_| dispatch(state, Command::Download { url: url(), name: name(), sha256: (!hash().is_empty()).then_some(hash()), models_directory: models_directory() }), "Start download" } } }
        if state.data.read().downloads.is_empty() { EmptyState { compact: true, title: rsx! { "No downloads" }, body: rsx! { "Your downloads will appear here." } } }
        for download in &state.data.read().downloads {
            { let id = download.id; let running = matches!(download.state, DownloadState::Queued | DownloadState::Running);
              rsx! { Transfer { key: "{id}", label: name!("Download progress"), title: rsx! { "{download.name}" },
                  meta: rsx! { "{download.received} bytes received" },
                  progress: download.total.filter(|t| *t > 0).map(|total| ProgressValue::Of { value: download.received as f64, max: total as f64 }),
                  status: rsx! { Badge { "{download.state:?}" } },
                  actions: rsx! { if running { Button { variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::CancelDownload { id }), "Cancel" } } },
                  if let Some(error) = download.failure_report() { ErrorNotice { report: error, title: "Download failed".to_string() } }
              } }
            }
        }
    } }
}
#[component]
pub(crate) fn Documents() -> Element {
    let state = use_context::<State>();
    let mut project = use_signal(String::new);
    let mut path = use_signal(String::new);
    let mut output = use_signal(String::new);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let read = move |command| {
        spawn(async move {
            match call(command).await {
                Ok(Reply::Text(text)) => {
                    failure.set(None);
                    output.set(text);
                }
                Err(e) => {
                    output.set(String::new());
                    failure.set(Some(e));
                }
                _ => {}
            }
        });
    };
    rsx! { PageFrame { icon: IconName::File, title: "Files & git", description: "Read a project file or inspect its Git status.",
        GridAuto {
            Field { label: rsx! { "Project" }, NativeSelect { value: project(), onchange: move |v| project.set(v), option { value: "", "Select a project…" } for p in &state.data.read().projects { option { value: "{p.id}", "{p.name}" } } } }
            Field { label: rsx! { "Document path" }, Input { value: ReadSignal::from(path), oninput: move |v| path.set(v), placeholder: "Path relative to your project" } }
        }
        Cluster {
            Button { variant: ButtonVariant::Primary, onclick: move |_| if let Ok(project) = Uuid::parse_str(&project()) { read(Command::ReadDocument { project, path: path() }); }, "Read document" }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| if let Ok(project) = Uuid::parse_str(&project()) { read(Command::GitStatus { project }); }, "Git status" }
        }
        if let Some(report) = failure() { ErrorNotice { report } }
        Card { CardBody { if output().is_empty() { EmptyState { compact: true, title: rsx! { "No text to display" }, body: rsx! { "Select a project to read a document or inspect Git status. Empty files return no text." } } } else { pre { class: "a206-document", "{output}" } } } }
    } }
}
#[component]
pub(crate) fn Security() -> Element {
    rsx! { PageFrame { icon: IconName::Lock, title: "Security", description: "Manage vault authentication and gateway access.", settings_child: true,
        GridAuto {
            Card { CardHeader { CardTitle { "Tool access" } } CardBody { p { "New conversations have no tool permissions. Subagents cannot receive more access than their parent or mode allows. Extensions require explicit grants." } } }
            Card { CardHeader { CardTitle { "Encrypted vault" } } CardBody { p { "Credentials stay encrypted when locked. Unlock the vault and pair the gateway before using provider credentials." } } }
            Card { CardHeader { CardTitle { "Verified SSH" } } CardBody { p { "Remote connections use your OpenSSH configuration and verified host keys. Gateway setup shows an unknown host's fingerprint and trusts it only after you confirm it." } } }
        }
        VaultControls {}
        GatewayControls {}
        Alert { title: rsx! { "Other credential operations" },
            if crate::terminal_mode() {
                "Vault controls are unavailable in the TUI. Use the desktop client or `agent206 vault` on the gateway host for credential operations. Agent-requested credential use is unavailable."
            } else {
                "Security can list and delete credentials, edit their policies and destinations, enable or disable them, add API keys, and remove an enrolled authenticator after password and code verification. Use `agent206 vault` on the gateway host for other entry kinds. Agent-requested credential use is unavailable."
            }
        }
    } }
}
/// Shared vault controls, with an explicit refusal on unsupported renderers.
#[component]
pub(crate) fn VaultControls() -> Element {
    rsx! { crate::vault::VaultSection {} }
}
#[component]
pub(crate) fn Joshua() -> Element {
    let mut state = use_context::<State>();
    let mut label = use_signal(String::new);
    let mut model = use_signal(String::new);
    let mut port = use_signal(String::new);
    let mut remote = use_signal(String::new);
    let mut service_status =
        use_signal(|| "Check status to inspect the managed process.".to_owned());
    rsx! { PageFrame { icon: IconName::Terminal, title: "Joshua", description: "Run a model from ~/models locally or over SSH.", settings_child: true,
        Card { CardHeader { CardTitle { "Managed inference" } } CardBody { GridAuto {
            Field { label: rsx! { "Connection name" }, Input { value: ReadSignal::from(label), oninput: move |v| label.set(v) } }
            Field { label: rsx! { "Model filename in ~/models" }, Input { value: ReadSignal::from(model), oninput: move |v| model.set(v) } }
            Field { label: rsx! { "API port" }, Input { value: ReadSignal::from(port), oninput: move |v| port.set(v), r#type: InputType::Number } }
            Field { label: rsx! { "SSH endpoint (optional)" }, Input { value: ReadSignal::from(remote), oninput: move |v| remote.set(v), placeholder: "ssh://user@host" } }
        } Text { tone: TextTone::Muted, "{service_status}" } }
        CardFooter {
            Button { variant: ButtonVariant::Primary, onclick: move |_| { if let Ok(port) = port().parse() { dispatch(state, Command::StartJoshua { label: label(), model_file: model(), port, remote: (!remote().is_empty()).then_some(remote()) }); } else { state.status.set("Enter a valid API port".into()); } }, "Start Joshua" }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| dispatch(state, Command::StopJoshua), "Stop managed process" }
            Button { variant: ButtonVariant::Ghost, onclick: move |_| { spawn(async move { if let Ok(Reply::Text(text)) = call(Command::JoshuaStatus).await { service_status.set(text); } }); }, "Check status" }
        } }
        Cluster {
            LinkButton { variant: ButtonVariant::Secondary, href: Route::Downloads {}.to_string(), "Download a model" }
            LinkButton { variant: ButtonVariant::Secondary, href: Route::Providers {}.to_string(), "Discover models" }
        }
        Alert { title: rsx! { "Service ownership" }, "Start requires an installed joshua executable. Stop affects only the process started here. To switch models, stop it and start the selected file. Remote release installation and updating are not implemented yet." }
    } }
}

#[component]
pub(crate) fn Gateway() -> Element {
    let state = use_context::<State>();
    let report = state.gateway.read();
    let info = report.as_ref().and_then(|report| report.info.as_ref());
    rsx! { PageFrame { icon: IconName::Terminal, title: "Gateway", description: "Manage the gateway shared by your clients. Starting a process and completing its security setup are separate steps.", settings_child: true,
        GatewayControls {}
        Card { variant: CardVariant::Elevated,
            CardHeader { CardTitle { "Connection details" } }
            CardBody {
                Text { tone: TextTone::Muted, {report.as_ref().map(|report| report.target.clone()).unwrap_or_else(|| "Checking configured connection…".into())} }
                if let Some(info) = info {
                    dl { class: "a206-fact-grid",
                        dt { "Process" } dd { "{info.pid}" }
                        dt { "Version / protocol" } dd { "{info.version} / {info.protocol}" }
                        dt { "Uptime" } dd { "{info.uptime_seconds} seconds" }
                        dt { "Data directory" } dd { "{info.data_dir}" }
                        dt { "Active work" } dd { "{info.active_runs} agent runs · {info.active_downloads} downloads" }
                        dt { "Accepting work" } dd { match info.accepting_work { Some(true) => "Yes", Some(false) => "No · shutdown cleanup", None => "Not reported" } }
                        dt { "Vault pairing" } dd { match info.vault_paired { Some(true) => "Holds a pairing (void once the vault locks)", Some(false) => "Not paired", None => "Not reported" } }
                    }
                }
                if let Some(error) = report.as_ref().and_then(|report| report.failure_report()) {
                    ErrorNotice { report: error, title: "Connection needs attention".to_string() }
                }
            }
            CardFooter { Button { variant: ButtonVariant::Secondary, onclick: move |_| { let mut setup = state.setup; setup.set(true); }, "Change gateway" } }
        }
        HealthChecks {}
        Card { variant: CardVariant::Subtle, CardHeader { CardTitle { "Security setup" } }
            CardBody { p {
                if crate::terminal_mode() {
                    "Vault controls are unavailable in the TUI. Use the desktop client or `agent206 vault` on the gateway host to create, unlock and pair the vault, enroll two-factor authentication and add credentials. A running gateway is not proof that the vault is set up."
                } else {
                    "The separate vault broker holds API keys and performs authenticated provider requests, so the gateway never sees them. Create, unlock and pair it, and enroll two-factor authentication, from the Security page or with `agent206 vault`; add credentials with `agent206 vault add`. A running gateway is not proof that the vault is set up."
                }
            } }
            CardFooter { LinkButton { href: Route::Security {}.to_string(), variant: ButtonVariant::Secondary, "Open Security" } }
        }
        Alert { title: rsx! { "Shared service" }, "Stop and restart interrupt work for every connected client. Owned agent runs, downloads and the local Joshua child are cleaned up before stop is acknowledged. Start is always an explicit action after a stop; reconnect only attaches to an existing gateway." }
    } }
}
#[component]
fn GatewayControls() -> Element {
    use a206_core::{GatewayAction, GatewayPhase};
    let state = use_context::<State>();
    let busy = (state.gateway_busy)();
    let running = state
        .gateway
        .read()
        .as_ref()
        .is_some_and(|report| report.phase == GatewayPhase::Running);
    let mut confirm = use_signal(|| None::<GatewayAction>);
    let stopped = state
        .gateway
        .read()
        .as_ref()
        .is_some_and(|report| report.phase == GatewayPhase::Stopped);
    let label = match state.gateway.read().as_ref().map(|report| report.phase) {
        Some(GatewayPhase::Running) => "Running",
        Some(GatewayPhase::Stopped) => "Stopped",
        Some(GatewayPhase::Offline) => "Offline",
        None => "Checking connection",
    };
    let availability = Availability::enabled_when(busy.is_none());
    rsx! { Card { variant: CardVariant::Feature,
        CardHeader { CardTitle { Cluster { tag: HtmlTag::Span, gap: ClusterGap::S2, inline: true, Icon { name: IconName::Terminal, size: IconSize::Sm } "Gateway controls" } }
            Badge { tone: if running { BadgeTone::Success } else { BadgeTone::Warning }, dot: true,
                if let Some(action) = busy { "{action:?} in progress" } else { "{label}" }
            }
        }
        CardBody { p { class: "a206-gateway-copy", if running { "Connected to the configured gateway." } else { "Start the gateway, or reconnect if another client has started it." } } }
        CardFooter {
            Button { variant: ButtonVariant::Primary, availability: if !running { availability.clone() } else { Availability::Disabled }, busy: busy == Some(GatewayAction::Start),
                onclick: move |_| crate::control_gateway(state, GatewayAction::Start), Icon { name: IconName::Play, size: IconSize::Sm } "Start gateway" }
            Button { variant: ButtonVariant::Secondary, availability: if !stopped { availability.clone() } else { Availability::Disabled },
                onclick: move |_| confirm.set(Some(GatewayAction::Stop)), Icon { name: IconName::Stop, size: IconSize::Sm } "Stop gateway" }
            Button { variant: ButtonVariant::Secondary, availability: if !stopped { availability.clone() } else { Availability::Disabled },
                onclick: move |_| confirm.set(Some(GatewayAction::Restart)), Icon { name: IconName::Refresh, size: IconSize::Sm } "Restart gateway" }
            Button { variant: ButtonVariant::Secondary, availability,
                onclick: move |_| crate::control_gateway(state, GatewayAction::Reconnect), Icon { name: IconName::Link, size: IconSize::Sm } "Reconnect" }
        }
        if let Some(action) = confirm() {
            CardBody { Alert { title: rsx! { "Interrupt shared work?" }, "This affects all clients, active agent runs, downloads and managed local inference.",
                Button { variant: ButtonVariant::Danger, onclick: move |_| { confirm.set(None); crate::control_gateway(state, action); }, if action == GatewayAction::Stop { "Confirm stop" } else { "Confirm restart" } }
                Button { variant: ButtonVariant::Ghost, onclick: move |_| confirm.set(None), "Keep running" }
            } }
        }
    } }
}
