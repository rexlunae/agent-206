//! MCP servers: user-configured tool servers the gateway runs in isolation.
use crate::{Saving, State, dispatch, error::ErrorNotice, forms::PageSection, use_snapshot};
use a206_core::{
    Capability, Command, McpHttp, McpServerConfig, McpServerState, McpServerStatus, ToolPolicy,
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
                    body: rsx! { "Add a local stdio MCP server, or a remote one reached over HTTP, to expose its tools under gateway isolation and per-tool approval policies." },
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
                if let Some(report) = status.resources_failure.clone() {
                    ErrorNotice { report, title: "MCP resources failed to load".to_string() }
                }
                if let Some(report) = status.prompts_failure.clone() {
                    ErrorNotice { report, title: "MCP prompts failed to load".to_string() }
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
    let mut place = use_signal(|| LOCAL.to_owned());
    let mut url = use_signal(String::new);
    let mut credential = use_signal(String::new);
    let mut reset = move || {
        place.set(LOCAL.to_owned());
        url.set(String::new());
        credential.set(String::new());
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
    let remote = place() == REMOTE;
    let workspace = !remote && authority.read().contains(&Capability::ReadWorkspace);
    let ready = open
        && !name().trim().is_empty()
        && if remote {
            !url().trim().is_empty()
        } else {
            !executable().trim().is_empty() && !root().trim().is_empty()
        }
        && (!workspace || project().is_some());
    rsx! {
        Dialog {
            open,
            onclose: move |_| close(),
            title: rsx! { "Add an MCP server" },
            description: open.then(|| rsx! { "A local program that speaks MCP over stdio, or a remote server reached over HTTP. It stays off until you enable it." }),
            size: DialogSize::Lg,
            scrollable: true,
            close_label: name!("Close add MCP server"),
            footer: open.then(|| rsx! {
                Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!sending), onclick: move |_| close(), "Cancel" }
                Button {
                    variant: ButtonVariant::Primary,
                    availability: Availability::enabled_when(ready && !sending),
                    onclick: move |_| {
                        let entry = if remote {
                            remote_entry(name(), url(), credential())
                        } else {
                            let capabilities = authority();
                            McpServerConfig {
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
                        }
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
                    Field {
                        label: rsx! { "Where it runs" },
                        Select {
                            label: name!("Where the MCP server runs"),
                            value: ReadSignal::from(use_memo(move || Some(place()))),
                            options: vec![
                                SelectChoice::new(LOCAL, "A program on this computer"),
                                SelectChoice::new(REMOTE, "A remote server over HTTP"),
                            ],
                            onchange: move |choice: String| place.set(choice),
                        }
                    }
                    if remote {
                        GridAuto {
                            Field {
                                label: rsx! { "Name" },
                                hint: rsx! { "Lowercase letters, digits and hyphens." },
                                Input { value: ReadSignal::from(name), oninput: move |v| name.set(v), placeholder: "tracker" }
                            }
                            Field {
                                label: rsx! { "Server address" },
                                hint: rsx! { "The server's MCP endpoint: HTTPS, or HTTP only to this computer." },
                                Input { value: ReadSignal::from(url), oninput: move |v| url.set(v), placeholder: "https://mcp.example.com/mcp" }
                            }
                            Field {
                                label: rsx! { "Vault credential" },
                                hint: rsx! { "Optional. The name of a vault entry bound to this server's address; the vault sends it as a bearer token, and the gateway never sees it." },
                                Input { value: ReadSignal::from(credential), oninput: move |v| credential.set(v), placeholder: "Vault entry name" }
                            }
                        }
                        Text { tone: TextTone::Muted, "A remote server holds network access only: a conversation can use it only when it may reach the network, and each call sends what the tool is given to that server." }
                    } else {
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
                            AuthorityBox { key: "{label}", capability, label, authority }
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
}

/// One authority of a new local server, shown as `authority` holds it, so
/// a box mounted again (after a switch to Remote and back) shows what will
/// be saved.
#[component]
fn AuthorityBox(
    capability: Capability,
    label: &'static str,
    mut authority: Signal<std::collections::BTreeSet<Capability>>,
) -> Element {
    let checked = use_memo(move || CheckState::from(authority.read().contains(&capability)));
    rsx! {
        Checkbox {
            label: rsx! { "{label}" },
            checked: ReadSignal::from(checked),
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

/// The add dialog's choices of where a server runs.
const LOCAL: &str = "local";
const REMOTE: &str = "remote";

/// A remote server entry as the add dialog saves it: off, asking for every
/// tool, with network authority only.
fn remote_entry(name: String, url: String, credential: String) -> McpServerConfig {
    let credential = credential.trim();
    McpServerConfig {
        name: name.trim().to_owned(),
        enabled: false,
        executable: String::new(),
        runtime_root: String::new(),
        http: Some(McpHttp {
            url: url.trim().to_owned(),
            credential: (!credential.is_empty()).then(|| credential.to_owned()),
        }),
        args: vec![],
        env: Default::default(),
        capabilities: [Capability::Network].into(),
        project: None,
        default_policy: ToolPolicy::Ask,
        tools: Default::default(),
        timeout_seconds: None,
        program_directories: false,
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

    #[test]
    fn a_remote_server_is_added_with_its_address_and_credential_and_network_only() {
        use std::{cell::RefCell, rc::Rc};
        let saved = Rc::new(RefCell::new(Vec::<McpServerConfig>::new()));
        let answered = saved.clone();
        let mut page = Live::page_answering(
            crate::empty_snapshot(),
            || rsx! { McpServers {} },
            move |command| match command {
                Command::SaveSettings(settings) => {
                    *answered.borrow_mut() = settings.mcp_servers.clone();
                    Some(a206_core::Reply::Ok)
                }
                _ => None,
            },
        );
        page.click("fc-btn--secondary fc-btn--sm");
        page.choose("Where the MCP server runs", REMOTE);
        let html = page.html();
        assert!(html.contains("Server address"), "{html}");
        assert!(!html.contains("Server executable"), "{html}");
        let name = format!("r{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let url = format!("https://{}.example/mcp", uuid::Uuid::new_v4().simple());
        let credential = uuid::Uuid::new_v4().to_string();
        // The remote fields, in order: name, address, credential.
        page.type_nth("fc-input", 0, &name);
        page.type_nth("fc-input", 1, &url);
        page.type_nth("fc-input", 2, &format!(" {credential} "));
        page.click("fc-btn--primary");
        page.work();
        assert_eq!(
            *saved.borrow(),
            [remote_entry(name.clone(), url.clone(), credential.clone())]
        );
        let entry = saved.borrow()[0].clone();
        assert_eq!(entry.capabilities, [Capability::Network].into());
        assert_eq!(
            entry.http,
            Some(McpHttp {
                url,
                credential: Some(credential)
            })
        );
        assert!(entry.executable.is_empty() && !entry.enabled);
    }

    #[test]
    fn a_local_servers_authority_shows_what_it_keeps_after_a_switch_to_remote_and_back() {
        let mut page = Live::page(crate::empty_snapshot(), || rsx! { McpServers {} });
        page.click("fc-btn--secondary fc-btn--sm");
        let checked = |page: &Live| page.html().matches("checked=true").count();
        assert_eq!(checked(&page), 0);
        // "Run system commands", the last authority.
        page.check_nth("fc-check__input", AUTHORITY.len() - 1, true);
        assert_eq!(checked(&page), 1);
        page.choose("Where the MCP server runs", REMOTE);
        assert_eq!(checked(&page), 0, "{}", page.html());
        page.choose("Where the MCP server runs", LOCAL);
        // The box is made again and shows the authority the save would keep.
        assert_eq!(checked(&page), 1, "{}", page.html());
    }

    #[test]
    fn connected_server_shows_catalog_failures_alongside_its_tools() {
        use a206_core::{ErrorKind, ErrorReport, McpToolInfo};
        let server_name = format!("s{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let tool_name = format!("t{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let tool_desc = uuid::Uuid::new_v4().to_string();
        let res_msg = uuid::Uuid::new_v4().to_string();
        let res_cause = uuid::Uuid::new_v4().to_string();
        let res_id = uuid::Uuid::new_v4();
        let prompt_msg = uuid::Uuid::new_v4().to_string();
        let prompt_cause = uuid::Uuid::new_v4().to_string();
        let prompt_id = uuid::Uuid::new_v4();

        let mut snapshot = crate::empty_snapshot();
        snapshot.settings.mcp_servers.push(McpServerConfig {
            name: server_name.clone(),
            enabled: true,
            executable: "/opt/mcp/server".to_owned(),
            runtime_root: "/opt/mcp".to_owned(),
            http: None,
            args: vec![],
            env: Default::default(),
            capabilities: Default::default(),
            project: None,
            default_policy: ToolPolicy::Ask,
            tools: Default::default(),
            timeout_seconds: None,
            program_directories: false,
        });
        snapshot.mcp_servers.push(McpServerStatus {
            name: server_name,
            state: McpServerState::Connected,
            server: Some("srv".to_owned()),
            tools: vec![McpToolInfo {
                name: tool_name.clone(),
                title: None,
                description: Some(tool_desc.clone()),
                input_schema: r#"{"type":"object"}"#.to_owned(),
            }],
            resources: vec![],
            prompts: vec![],
            resources_failure: Some(
                ErrorReport::new(ErrorKind::Protocol, res_msg.clone())
                    .with_correlation(res_id)
                    .caused_by(ErrorReport::new(ErrorKind::Other, res_cause.clone())),
            ),
            prompts_failure: Some(
                ErrorReport::new(ErrorKind::Protocol, prompt_msg.clone())
                    .with_correlation(prompt_id)
                    .caused_by(ErrorReport::new(ErrorKind::Other, prompt_cause.clone())),
            ),
            failure: None,
        });

        let page = Live::page(snapshot, || rsx! { McpServers {} });
        let html = page.html();
        assert!(html.contains(McpServerState::Connected.label()), "{html}");
        assert!(html.contains(&tool_name), "{html}");
        assert!(html.contains(&tool_desc), "{html}");
        assert!(html.contains("MCP resources failed to load"), "{html}");
        assert!(html.contains(&res_msg), "{html}");
        assert!(html.contains(&res_cause), "{html}");
        assert!(html.contains(&res_id.to_string()), "{html}");
        assert!(html.contains("MCP prompts failed to load"), "{html}");
        assert!(html.contains(&prompt_msg), "{html}");
        assert!(html.contains(&prompt_cause), "{html}");
        assert!(html.contains(&prompt_id.to_string()), "{html}");
        assert!(!html.contains("MCP server failed"), "{html}");
        assert_eq!(
            html.matches("role=alert").count()
                + html.matches("role=\"alert\"").count()
                + html.matches("role=status").count()
                + html.matches("role=\"status\"").count(),
            2,
            "{html}"
        );
    }
}
