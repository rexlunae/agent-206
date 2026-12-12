//! MCP servers: user-configured tool servers the gateway runs in isolation.
use crate::{Saving, State, dispatch, error::ErrorNotice, forms::PageSection, use_snapshot};
use a206_core::{
    Capability, Command, McpServerConfig, McpServerState, McpServerStatus, ToolPolicy,
};
use fc_dioxus::prelude::*;

/// Authority an MCP server entry may hold, with the words shown for it.
const AUTHORITY: [(Capability, &str); 4] = [
    (Capability::Network, "Network access"),
    (Capability::ReadWorkspace, "Read its project"),
    (Capability::WriteWorkspace, "Change its project"),
    (Capability::Execute, "Run system commands"),
];

fn state_tone(state: McpServerState) -> BadgeTone {
    match state {
        McpServerState::Connected => BadgeTone::Success,
        McpServerState::Connecting => BadgeTone::Info,
        McpServerState::Failed => BadgeTone::Danger,
        McpServerState::Disconnected => BadgeTone::Neutral,
    }
}

#[component]
pub(crate) fn McpServers() -> Element {
    let mut adding = use_signal(|| false);
    let servers = use_snapshot(|snapshot| {
        snapshot
            .settings
            .mcp_servers
            .iter()
            .map(|config| {
                let status = snapshot
                    .mcp_servers
                    .iter()
                    .find(|s| s.name == config.name)
                    .cloned()
                    .unwrap_or_default();
                (config.clone(), status)
            })
            .collect::<Vec<_>>()
    });
    let server_list = servers.read();
    rsx! {
        PageSection {
            title: "MCP servers",
            note: "Tool servers you install yourself. Each runs isolated with only the authority you give it, and a conversation can use it only when its own permissions include all of that authority.",
            actions: (!server_list.is_empty()).then(|| rsx! {
                Button {
                    size: ButtonSize::Sm,
                    variant: ButtonVariant::Secondary,
                    aria_haspopup: "dialog",
                    onclick: move |_| adding.set(true),
                    Icon { name: IconName::Plus, size: IconSize::Sm } "Add MCP server"
                }
            }),
            if server_list.is_empty() {
                EmptyState {
                    compact: true,
                    title: rsx! { "No MCP servers configured" },
                    body: rsx! { "Add a local stdio MCP server to expose its tools under gateway isolation and per-tool approval policies." },
                    actions: rsx! {
                        Button {
                            size: ButtonSize::Sm,
                            variant: ButtonVariant::Secondary,
                            aria_haspopup: "dialog",
                            onclick: move |_| adding.set(true),
                            Icon { name: IconName::Plus, size: IconSize::Sm } "Add MCP server"
                        }
                    },
                }
            } else {
                Stack { gap: StackGap::S3,
                    for (config, status) in server_list.iter() {
                        McpServerCard { key: "{config.name}", config: config.clone(), status: status.clone() }
                    }
                }
            }
        }
        // Keep the dialog mounted while closed so the platform closes it and
        // restores focus to the Add MCP server button; closed, its body holds
        // nothing and reads nothing.
        AddMcpServerDialog { open: adding(), onclose: move |_| adding.set(false) }
    }
}

/// Save settings with the server entries changed by `edit`.
fn save_servers(state: State, edit: impl FnOnce(&mut Vec<McpServerConfig>)) {
    state.save_settings(|settings| {
        edit(&mut settings.mcp_servers);
    });
}

#[component]
fn McpServerCard(config: McpServerConfig, status: McpServerStatus) -> Element {
    let state = use_context::<State>();
    let name = config.name.clone();
    // Reactive on the prop, so a change saved elsewhere reaches this control.
    let enabled = config.enabled;
    let enabled = use_memo(use_reactive!(|enabled| CheckState::from(enabled)));
    let programs = config.program_directories;
    let programs = use_memo(use_reactive!(|programs| CheckState::from(programs)));
    let authority = AUTHORITY
        .iter()
        .filter(|(c, _)| config.capabilities.contains(c))
        .map(|(_, label)| *label)
        .chain(config.program_directories.then_some("Program directories"))
        .collect::<Vec<_>>();
    let running = matches!(
        status.state,
        McpServerState::Connected | McpServerState::Connecting
    );
    let tone = state_tone(status.state);
    // A remote server is where it is reached; a local one, what runs.
    let place = config
        .http
        .as_ref()
        .map_or(config.executable.as_str(), |http| http.url.as_str());
    rsx! { Card { variant: CardVariant::Subtle,
        CardHeader {
            CardHeading {
                CardTitle { "{config.name}" }
                CardSubtitle { code { "{place}" } }
                if let Some(server) = &status.server {
                    Text { tone: TextTone::Muted, "Reports itself as {server}" }
                }
            }
            Badge { tone, dot: status.state == McpServerState::Connected, "{status.state.label()}" }
        }
        CardBody {
            Stack { gap: StackGap::S3,
                Text { tone: TextTone::Muted, if authority.is_empty() { "No network, project or command access." } else { {format!("Authority: {}", authority.join(", "))} } }
                Stack { gap: StackGap::S1,
                    Checkbox {
                        label: rsx! { "Enabled" },
                        checked: ReadSignal::from(enabled),
                        onchange: {
                            let name = name.clone();
                            move |on: bool| save_servers(state, |servers| {
                                for s in servers.iter_mut().filter(|s| s.name == name) { s.enabled = on; }
                            })
                        },
                    }
                    if config.http.is_none() { Checkbox {
                        label: rsx! { "Use program directories" },
                        hint: rsx! { "Mounts the program directories chosen in Settings, Commands & git, read-only, with their programs on the server's PATH. Changing this stops a running server; connect it again to use them." },
                        checked: ReadSignal::from(programs),
                        onchange: {
                            let name = name.clone();
                            move |on: bool| save_servers(state, |servers| {
                                for s in servers.iter_mut().filter(|s| s.name == name) { s.program_directories = on; }
                            })
                        },
                    } }
                }
                if let Some(report) = status.failure.clone() {
                    ErrorNotice { report, title: "MCP server failed".to_string() }
                }
                if status.tools.is_empty() {
                    Text { tone: TextTone::Muted, if status.state == McpServerState::Connected { "This server offers no tools." } else { "Connect the server to see its tools." } }
                } else {
                    Disclosure {
                        boxed: true,
                        open: true,
                        summary: rsx! { "Tools" },
                        hint: rsx! { "{crate::extensions::count_label(status.tools.len(), \"tool\", \"tools\")}" },
                        Stack { gap: StackGap::S2,
                            for tool in &status.tools {
                                ToolRow {
                                    key: "{tool.name}",
                                    server: config.name.clone(),
                                    tool: tool.name.clone(),
                                    description: tool.description.clone().unwrap_or_default(),
                                    policy: config.policy(&tool.name),
                                }
                            }
                        }
                    }
                }
            }
        }
        CardFooter { divided: true,
            if running {
                Button {
                    size: ButtonSize::Sm,
                    variant: ButtonVariant::Secondary,
                    onclick: { let name = name.clone(); move |_| dispatch(state, Command::DisconnectMcpServer { name: name.clone() }) },
                    "Disconnect"
                }
            } else {
                Button {
                    size: ButtonSize::Sm,
                    variant: ButtonVariant::Secondary,
                    availability: Availability::enabled_when(config.enabled),
                    onclick: { let name = name.clone(); move |_| dispatch(state, Command::ConnectMcpServer { name: name.clone() }) },
                    "Connect"
                }
            }
            Button {
                size: ButtonSize::Sm,
                variant: ButtonVariant::Ghost,
                onclick: { let name = name.clone(); move |_| save_servers(state, |servers| servers.retain(|s| s.name != name)) },
                Icon { name: IconName::Trash, size: IconSize::Sm } "Remove server"
            }
        }
    } }
}

#[component]
fn ToolRow(server: String, tool: String, description: String, policy: ToolPolicy) -> Element {
    let state = use_context::<State>();
    let value = use_memo(use_reactive!(|policy| Some(policy.label().to_owned())));
    rsx! {
        Cluster { justify: ClusterJustify::Between, align: ClusterAlign::Center,
            Stack { gap: StackGap::S0,
                code { "{tool}" }
                if !description.is_empty() { Text { tone: TextTone::Muted, "{description}" } }
            }
            Select {
                label: name!("Policy for this tool"),
                value: ReadSignal::from(value),
                options: ToolPolicy::ALL.into_iter().map(|p| SelectChoice::new(p.label(), p.label())).collect(),
                onchange: move |label: String| {
                    let Some(policy) = ToolPolicy::ALL.into_iter().find(|p| p.label() == label) else { return };
                    let tool = tool.clone();
                    save_servers(state, |servers| {
                        for s in servers.iter_mut().filter(|s| s.name == server) { s.tools.insert(tool.clone(), policy); }
                    });
                },
            }
        }
    }
}

#[component]
fn AddMcpServerDialog(open: bool, onclose: EventHandler<()>) -> Element {
    let state = use_context::<State>();
    let saving = Saving::use_new();
    let mut name = use_signal(String::new);
    let mut executable = use_signal(String::new);
    let mut root = use_signal(String::new);
    let mut args = use_signal(String::new);
    let mut project = use_signal(|| None::<String>);
    let mut authority = use_signal(std::collections::BTreeSet::<Capability>::new);
    let mut reset = move || {
        name.set(String::new());
        executable.set(String::new());
        root.set(String::new());
        args.set(String::new());
        project.set(None);
        authority.write().clear();
        saving.dismiss();
    };
    use_effect(move || {
        if saving.saved() {
            reset();
            onclose.call(());
        }
    });
    let mut close = move || {
        if !saving.sending() {
            reset();
            onclose.call(());
        }
    };
    let sending = saving.sending();
    let workspace = authority.read().contains(&Capability::ReadWorkspace);
    let ready = open
        && !name().trim().is_empty()
        && !executable().trim().is_empty()
        && !root().trim().is_empty()
        && (!workspace || project().is_some());
    rsx! {
        Dialog {
            open,
            onclose: move |_| close(),
            title: rsx! { "Add an MCP server" },
            description: open.then(|| rsx! { "A local program that speaks MCP over stdio. It stays off until you enable it." }),
            size: DialogSize::Lg,
            scrollable: true,
            close_label: name!("Close add MCP server"),
            footer: open.then(|| rsx! {
                Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!sending), onclick: move |_| close(), "Cancel" }
                Button {
                    variant: ButtonVariant::Primary,
                    availability: Availability::enabled_when(ready && !sending),
                    onclick: move |_| {
                        let capabilities = authority();
                        let entry = McpServerConfig {
                            name: name().trim().to_owned(),
                            enabled: false,
                            executable: executable().trim().to_owned(),
                            runtime_root: root().trim().to_owned(),
                            http: None,
                            args: args()
                                .lines()
                                .map(str::trim)
                                .filter(|a| !a.is_empty())
                                .map(str::to_owned)
                                .collect(),
                            env: Default::default(),
                            project: capabilities
                                .contains(&Capability::ReadWorkspace)
                                .then(|| project().and_then(|id| id.parse().ok()))
                                .flatten(),
                            capabilities,
                            default_policy: ToolPolicy::Ask,
                            tools: Default::default(),
                            timeout_seconds: None,
                            program_directories: false,
                        };
                        state.save_settings_for(saving, |settings| settings.mcp_servers.push(entry));
                    },
                    if sending { "Saving…" } else { "Add server" }
                }
            }),
            if open {
                Stack { gap: StackGap::S3,
                    if let Some(report) = saving.rejected() {
                        ErrorNotice { report, title: "Not saved".to_string(), dismiss: move |()| saving.dismiss() }
                    }
                    GridAuto {
                        Field {
                            label: rsx! { "Name" },
                            hint: rsx! { "Lowercase letters, digits and hyphens." },
                            Input { value: ReadSignal::from(name), oninput: move |v| name.set(v), placeholder: "files" }
                        }
                        Field {
                            label: rsx! { "Server executable" },
                            Input { value: ReadSignal::from(executable), oninput: move |v| executable.set(v), placeholder: "Absolute executable path" }
                        }
                        Field {
                            label: rsx! { "Installation directory" },
                            hint: rsx! { "Contains the executable and everything it loads. Not your home, project or private state directory." },
                            Input { value: ReadSignal::from(root), oninput: move |v| root.set(v), placeholder: "Absolute installation directory" }
                        }
                        Field {
                            label: rsx! { "Arguments" },
                            hint: rsx! { "One per line. Never put credentials here." },
                            Textarea { value: ReadSignal::from(args), oninput: move |v| args.set(v), rows: "2" }
                        }
                    }
                    Stack { gap: StackGap::S1,
                        Text { overline: true, tone: TextTone::Muted, "Authority" }
                        for (capability, label) in AUTHORITY {
                            Checkbox {
                                key: "{label}",
                                label: rsx! { "{label}" },
                                onchange: move |on: bool| {
                                    let mut set = authority.write();
                                    if on {
                                        set.insert(capability);
                                        if capability == Capability::WriteWorkspace {
                                            set.insert(Capability::ReadWorkspace);
                                        }
                                    } else {
                                        set.remove(&capability);
                                        if capability == Capability::ReadWorkspace {
                                            set.remove(&Capability::WriteWorkspace);
                                        }
                                    }
                                },
                            }
                        }
                    }
                    if workspace {
                        McpProjectSelect { project }
                    }
                }
            }
        }
    }
}

/// Project selector for an MCP server with workspace authority, mounted only
/// while the add dialog is open so a closed dialog reads nothing.
#[component]
fn McpProjectSelect(mut project: Signal<Option<String>>) -> Element {
    let projects = use_snapshot(|snapshot| {
        snapshot
            .projects
            .iter()
            .map(|p| (p.id.to_string(), p.name.clone()))
            .collect::<Vec<_>>()
    });
    rsx! {
        Field {
            label: rsx! { "Project" },
            Select {
                label: name!("Project this server may use"),
                value: ReadSignal::from(project),
                placeholder: "Choose a project",
                options: projects
                    .read()
                    .iter()
                    .map(|(id, name)| SelectChoice::new(id.clone(), name.clone()))
                    .collect(),
                onchange: move |id: String| project.set(Some(id)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::tests::Live;

    #[test]
    fn mcp_servers_shows_empty_state_and_opens_and_closes_add_dialog() {
        let mut page = Live::page(crate::empty_snapshot(), || rsx! { McpServers {} });
        let html = page.html();
        assert!(html.contains("No MCP servers configured"), "{html}");
        assert!(!html.contains("Server executable"), "{html}");
        page.click("fc-btn--secondary fc-btn--sm");
        let html = page.html();
        assert!(html.contains("Add an MCP server"), "{html}");
        assert!(html.contains("Server executable"), "{html}");
        page.click_named("Close add MCP server");
        let html = page.html();
        assert!(!html.contains("Server executable"), "{html}");
        assert!(html.contains("Add an MCP server</h2>"), "{html}");
    }
}
