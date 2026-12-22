//! The Extensions page: grants are a user operation in trusted chrome, and
//! panels are typed descriptions rendered here, never extension markup.
mod card;
mod install;
mod panel;
mod proposal;

use crate::{PageFrame, call, error::ErrorNotice, route::Route, use_snapshot};
use a206_core::{
    Command, ErrorReport, PluginSource, Reply,
    extension::{ToolSpec, TriggerSpec, UiEvent, View},
};
use card::ExtensionCard;
use fc_dioxus::prelude::*;
use install::InstallExtensionDialog;
use panel::Nodes;
use proposal::ProposalCard;
use uuid::Uuid;

/// The panel being shown, and what reopens it after a button press.
#[derive(Clone, PartialEq)]
pub(super) struct Open {
    pub(super) extension: String,
    pub(super) panel: String,
    pub(super) title: String,
}

#[component]
pub(crate) fn Extensions() -> Element {
    let mut installing = use_signal(|| false);
    let mut project = use_signal(String::new);
    let open = use_signal(|| None::<Open>);
    let view = use_signal(|| None::<View>);
    let failure = use_signal(|| None::<ErrorReport>);
    // Each request bumps the generation; only the latest reply is shown, so a
    // slow earlier reply cannot replace a newer panel.
    let generation = use_signal(|| 0_u64);
    let show = move |target: Open, project_value: String, event: Option<UiEvent>| {
        let (mut open, mut view, mut failure, mut generation) = (open, view, failure, generation);
        let project = Uuid::parse_str(&project_value).ok();
        let request = generation() + 1;
        generation.set(request);
        // Clear the old panel so its buttons cannot be pressed for the wrong one.
        view.set(None);
        failure.set(None);
        open.set(Some(target.clone()));
        spawn(async move {
            let command = Command::OpenPanel {
                extension: target.extension,
                panel: target.panel,
                project,
                event,
            };
            let reply = call(command).await;
            if generation() != request {
                return;
            }
            match reply {
                Ok(Reply::Panel(panel)) => view.set(Some(panel)),
                Ok(_) => {}
                Err(report) => failure.set(Some(report)),
            }
        });
    };
    let close_panel = move || {
        let (mut open, mut view, mut failure, mut generation) = (open, view, failure, generation);
        generation.set(generation().wrapping_add(1));
        open.set(None);
        view.set(None);
        failure.set(None);
    };

    let plugins = use_snapshot(|snapshot| snapshot.plugins.clone());
    let proposals = use_snapshot(|snapshot| snapshot.extension_proposals.clone());
    let mcp_count = use_snapshot(|snapshot| snapshot.settings.mcp_servers.len());

    let plugin_list = plugins.read();
    let proposal_list = proposals.read();
    let enabled_count = plugin_list.iter().filter(|p| p.enabled).count();
    let total_plugins = plugin_list.len();
    let mcp_total = mcp_count();

    rsx! { PageFrame {
        icon: Route::Extensions {}.icon(),
        title: "Extensions",
        description: "Enable WASM extensions, grant their permissions, review skills and manage MCP servers.",
        actions: rsx! {
            Button {
                size: ButtonSize::Sm,
                variant: ButtonVariant::Primary,
                aria_haspopup: "dialog",
                onclick: move |_| installing.set(true),
                Icon { name: IconName::Plus, size: IconSize::Sm } "Install extension"
            }
        },
        Tabs { label: name!("Extensions manager"), default_value: "extensions",
            tabs: rsx! {
                Tab { value: "extensions", count: u32::try_from(total_plugins).ok(), "Extensions" }
                Tab { value: "skills", "Skills" }
                Tab { value: "mcp", count: u32::try_from(mcp_total).ok(), "MCP servers" }
            },
            TabPanel { value: "extensions", keep_mounted: true,
                Stack { gap: StackGap::S4,
                    Proposals { proposals: proposal_list.clone() }
                    if plugin_list.is_empty() {
                        EmptyState {
                            title: rsx! { "No extensions loaded" },
                            icon: rsx! { Icon { name: IconName::Code } },
                            body: rsx! { "Bundled and installed WASM extensions appear here. Use Install extension to add a package from disk." },
                        }
                    } else {
                        Text { tone: TextTone::Muted, "{enabled_count} of {total_plugins} enabled" }
                        Stack { gap: StackGap::S4,
                            for plugin in plugin_list.iter() {
                                ExtensionCard {
                                    key: "{plugin.id}",
                                    plugin: plugin.clone(),
                                    onopen: move |target| show(target, project(), None),
                                }
                            }
                        }
                    }
                }
            }
            TabPanel { value: "skills", keep_mounted: true,
                Stack { gap: StackGap::S4, crate::skills::Skills {} }
            }
            TabPanel { value: "mcp", keep_mounted: true,
                Stack { gap: StackGap::S4, crate::mcp::McpServers {} }
            }
        }
        // Dialogs stay mounted while closed so the platform closes them and
        // restores focus to the control that opened them; closed, their bodies
        // hold nothing and read nothing.
        InstallExtensionDialog { open: installing(), onclose: move |_| installing.set(false) }
        {
            let active_panel = open();
            let panel_open = active_panel.is_some();
            let panel_title = active_panel
                .as_ref()
                .map_or_else(|| "Extension panel".to_owned(), |target| target.title.clone());
            rsx! { Dialog {
                open: panel_open,
                onclose: move |_| close_panel(),
                title: rsx! { "{panel_title}" },
                size: DialogSize::Lg,
                scrollable: true,
                close_label: name!("Close extension panel"),
                footer: panel_open.then(|| rsx! {
                    Button { variant: ButtonVariant::Secondary, onclick: move |_| close_panel(), "Close" }
                }),
                if let Some(target) = active_panel {
                    ExtensionPanelBody {
                        project: project(),
                        failure: failure(),
                        view: view(),
                        onproject: {
                            let target = target.clone();
                            move |value: String| {
                                project.set(value.clone());
                                show(target.clone(), value, None);
                            }
                        },
                        onpress: move |element| show(target.clone(), project(), Some(UiEvent { element })),
                    }
                }
            } }
        }
    } }
}

/// Body of the extension panel dialog, mounted only while a panel is open so a
/// closed dialog reads nothing from the snapshot.
#[component]
fn ExtensionPanelBody(
    project: String,
    failure: Option<ErrorReport>,
    view: Option<View>,
    onproject: EventHandler<String>,
    onpress: EventHandler<String>,
) -> Element {
    let projects = use_snapshot(|snapshot| {
        snapshot
            .projects
            .iter()
            .map(|p| (p.id, p.name.clone()))
            .collect::<Vec<_>>()
    });
    rsx! {
        Stack { gap: StackGap::S3,
            Field {
                label: rsx! { "Project" },
                hint: rsx! { "Choose which project this panel inspects." },
                NativeSelect {
                    value: project,
                    onchange: move |value: String| onproject.call(value),
                    option { value: "", "No project" }
                    for (id, name) in projects.read().iter() {
                        option { key: "{id}", value: "{id}", "{name}" }
                    }
                }
            }
            if let Some(report) = failure {
                ErrorNotice { report, title: "Extension failed".to_string() }
            } else if let Some(panel) = view {
                Nodes { nodes: panel.nodes, onpress }
            } else {
                Cluster { gap: ClusterGap::S2,
                    Spinner { size: SpinnerSize::Sm, label: SpinnerLabel::Decorative }
                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Loading panel…" }
                }
            }
        }
    }
}

/// Packages agents prepared; nothing when there are none.
#[component]
fn Proposals(proposals: Vec<a206_core::ExtensionProposal>) -> Element {
    if proposals.is_empty() {
        return rsx! {};
    }
    rsx! {
        section { aria_label: "Prepared by agents",
            Stack { gap: StackGap::S3,
                Cluster { gap: ClusterGap::S2, align: ClusterAlign::Center,
                    h2 { "Prepared by agents" }
                    Badge { tone: BadgeTone::Warning, "{proposals.len()}" }
                }
                Text { tone: TextTone::Muted, "Review what each package asks for. Nothing here runs or has any permission; installing one adds it disabled, with nothing granted." }
                Stack { gap: StackGap::S3,
                    for proposal in proposals {
                        ProposalCard { key: "{proposal.digest}", proposal }
                    }
                }
            }
        }
    }
}

/// A singular or plural count phrase, such as "1 tool" or "7 tools".
pub(crate) fn count_label(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

/// The first characters of a package digest, enough to tell packages apart.
fn short(digest: &str) -> &str {
    digest.get(..12).unwrap_or(digest)
}

/// A package's digest, short, with the whole of it on hover. `origin` says
/// whose package it is: "installed" or "prepared".
#[component]
fn PackageDigest(origin: &'static str, digest: String) -> Element {
    rsx! { Badge { tone: BadgeTone::Neutral, outline: true, title: "SHA-256 of the {origin} package: {digest}", "Package {short(&digest)}" } }
}

/// Where the package came from. An installed one is marked as the user's and
/// shows its digest, so it cannot pass for a bundled extension by its name.
#[component]
fn PackageSource(source: PluginSource) -> Element {
    match source {
        PluginSource::Bundled => rsx! { Badge { "Bundled WASM" } },
        PluginSource::Installed { digest } => rsx! {
            Badge { tone: BadgeTone::Warning, "Installed by you" }
            PackageDigest { origin: "installed", digest }
        },
    }
}

/// The package's version, when it declares one.
#[component]
fn Version(version: String) -> Element {
    if version.is_empty() {
        return rsx! {};
    }
    rsx! { Badge { tone: BadgeTone::Neutral, outline: true, "Version {version}" } }
}

/// Where an extension's network permission may connect, as the user reads
/// it; nothing when it names no host.
#[component]
fn NetworkDestinations(hosts: Vec<String>) -> Element {
    if hosts.is_empty() {
        return rsx! {};
    }
    rsx! { Text { tone: TextTone::Muted, "{network_destinations(&hosts)}" } }
}

fn network_destinations(hosts: &[String]) -> String {
    if hosts.iter().any(|host| host == "*") {
        "Network: any public HTTPS site; private and local addresses are always refused.".into()
    } else {
        format!("Network: only {}", hosts.join(", "))
    }
}

/// The tools a package offers agents, folded in a disclosure so cards stay
/// scannable; nothing when it offers none.
#[component]
fn AgentTools(tools: Vec<ToolSpec>) -> Element {
    if tools.is_empty() {
        return rsx! {};
    }
    let summary_hint = count_label(tools.len(), "tool", "tools");
    rsx! {
        Disclosure {
            boxed: true,
            summary: rsx! { "Tools for agents" },
            hint: rsx! { "{summary_hint}" },
            List { divided: true,
                for tool in tools {
                    ListItem {
                        key: "{tool.name}",
                        headline: rsx! { code { "{tool.name}" } },
                        supporting: rsx! { "{tool.description}" },
                    }
                }
            }
        }
    }
}

/// The scheduled triggers a package offers, folded in a disclosure; nothing
/// when it offers none.
#[component]
fn AgentTriggers(triggers: Vec<TriggerSpec>) -> Element {
    if triggers.is_empty() {
        return rsx! {};
    }
    let summary_hint = count_label(triggers.len(), "trigger", "triggers");
    rsx! {
        Disclosure {
            boxed: true,
            summary: rsx! { "Triggers" },
            hint: rsx! { "{summary_hint}" },
            List { divided: true,
                for trigger in triggers {
                    ListItem {
                        key: "{trigger.name}",
                        headline: rsx! { code { "{trigger.name}" } },
                        supporting: rsx! { "{trigger.description}" },
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::tests::{Live, render_page};
    use a206_core::{
        Capability, ExtensionProposal, PluginSummary,
        extension::{PanelSpec, ToolSpec, TriggerSpec},
    };
    use proposal::Prepared;
    use std::collections::BTreeSet;

    fn render(source: PluginSource) -> String {
        fn root(source: PluginSource) -> Element {
            rsx! { PackageSource { source } }
        }
        let mut dom = VirtualDom::new_with_props(root, source);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    fn sample_plugin() -> PluginSummary {
        PluginSummary {
            id: "agent206.workspace".into(),
            name: "Workspace files".into(),
            description: "Lists, finds, searches, reads and edits files in a project workspace."
                .into(),
            capabilities: BTreeSet::from([Capability::ReadWorkspace, Capability::WriteWorkspace]),
            enabled: true,
            version: "0.7.0".into(),
            granted: BTreeSet::from([Capability::ReadWorkspace]),
            tools: vec![
                ToolSpec {
                    name: "list_directory".into(),
                    description: "List the entries of a directory.".into(),
                    capabilities: BTreeSet::from([Capability::ReadWorkspace]),
                    params: vec![],
                    side_effects: false,
                    whole_output: false,
                },
                ToolSpec {
                    name: "read_text_file".into(),
                    description: "Read a UTF-8 text file.".into(),
                    capabilities: BTreeSet::from([Capability::ReadWorkspace]),
                    params: vec![],
                    side_effects: false,
                    whole_output: false,
                },
            ],
            panels: vec![PanelSpec {
                id: "overview".into(),
                title: "Workspace overview".into(),
                capabilities: BTreeSet::from([Capability::ReadWorkspace]),
            }],
            triggers: vec![TriggerSpec {
                name: "file_changed".into(),
                description: "Fires when a watched file changes.".into(),
                capabilities: BTreeSet::from([Capability::ReadWorkspace]),
                params: vec![],
                side_effects: false,
                whole_output: false,
            }],
            hooks: vec![],
            hosts: vec![],
            source: PluginSource::Bundled,
        }
    }

    #[test]
    fn installed_packages_are_marked_with_their_digest() {
        let digest = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let html = render(PluginSource::Installed {
            digest: digest.clone(),
        });
        assert!(html.contains("Installed by you"), "{html}");
        assert!(html.contains(&digest[..12]), "{html}");
        assert!(html.contains(&digest), "{html}");
        assert!(!html.contains("Bundled"), "{html}");
        let html = render(PluginSource::Bundled);
        assert!(!html.contains("Installed"), "{html}");
    }

    #[test]
    fn prepared_packages_are_marked_as_an_agents() {
        fn root(digest: String) -> Element {
            rsx! { Prepared { digest } }
        }
        let digest = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut dom = VirtualDom::new_with_props(root, digest.clone());
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Prepared by an agent"), "{html}");
        assert!(html.contains(&digest), "{html}");
        assert!(!html.contains("Installed by you"), "{html}");
    }

    #[test]
    fn extensions_page_stacks_cards_with_headings_disclosed_tools_and_install_dialog() {
        let mut snapshot = crate::empty_snapshot();
        let plugin = sample_plugin();
        snapshot.plugins.push(plugin.clone());
        snapshot.extension_proposals.push(ExtensionProposal {
            digest: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
            thread: Uuid::new_v4(),
            proposed_at: 1,
            summary: PluginSummary {
                id: "community.sample".into(),
                name: "Sample proposal".into(),
                description: "Prepared for review.".into(),
                capabilities: BTreeSet::from([Capability::Network]),
                enabled: false,
                version: "0.1.0".into(),
                granted: BTreeSet::new(),
                tools: vec![],
                panels: vec![],
                triggers: vec![],
                hooks: vec![],
                hosts: vec!["example.invalid".into()],
                source: PluginSource::Bundled,
            },
        });
        let html = render_page(snapshot, || rsx! { Extensions {} });
        // Cards sit in a normal vertical stack, not a narrow multi-column grid.
        assert!(!html.contains("fc-grid-auto"), "{html}");
        // Card titles and subtitles sit inside CardHeading, not side-by-side in CardHeader.
        assert!(html.contains("fc-card__heading"), "{html}");
        // Status, permission summary, tools disclosure, triggers disclosure and proposal are shown.
        for expected in [
            "1 of 1 enabled",
            "Workspace files",
            "1 of 2 granted",
            "Tools for agents",
            "2 tools",
            "Triggers",
            "1 trigger",
            "Open Workspace overview",
            "Prepared by agents",
            "Sample proposal",
            "Install extension",
        ] {
            assert!(html.contains(expected), "{expected} missing: {html}");
        }
        // Install and panel dialogs stay mounted while closed for focus
        // restoration, but hold no body content until opened.
        assert!(!html.contains("Choose its plugin.toml"), "{html}");
        assert!(
            !html.contains("Choose which project this panel inspects."),
            "{html}"
        );
    }

    #[test]
    fn install_button_opens_install_dialog_and_tabs_switch_sections() {
        let mut snapshot = crate::empty_snapshot();
        snapshot.plugins.push(sample_plugin());
        let mut page = Live::page(snapshot, || rsx! { Extensions {} });
        // Open Install extension dialog from header button.
        page.click("fc-btn--primary fc-btn--sm");
        let html = page.html();
        assert!(html.contains("Choose its plugin.toml"), "{html}");
        // Close Install dialog; the dialog stays mounted so the platform
        // closes it and restores focus to its opener.
        page.click_named("Close install extension");
        let html = page.html();
        assert!(!html.contains("Choose its plugin.toml"), "{html}");
        assert!(html.contains("Install an extension</h2>"), "{html}");
        // Open panel dialog and verify project selector is inside it.
        page.click("fc-btn--secondary fc-btn--sm");
        let html = page.html();
        assert!(html.contains("Workspace overview"), "{html}");
        assert!(
            html.contains("Choose which project this panel inspects."),
            "{html}"
        );
        page.click_named("Close extension panel");
        let html = page.html();
        assert!(
            !html.contains("Choose which project this panel inspects."),
            "{html}"
        );
        assert!(html.contains("Extension panel</h2>"), "{html}");
        // Switch to MCP servers and Skills tabs cleanly.
        page.click_id("mcp");
        let html = page.html();
        assert!(html.contains("No MCP servers configured"), "{html}");
        assert!(html.contains("Add MCP server"), "{html}");
        page.click_id("skills");
        let html = page.html();
        assert!(html.contains("Profile skills"), "{html}");
    }

    #[test]
    fn uninstall_confirmation_opens_and_cancels_cleanly() {
        let mut snapshot = crate::empty_snapshot();
        let mut installed = sample_plugin();
        installed.id = "community.notes".into();
        installed.name = "Notes".into();
        installed.panels.clear();
        installed.source = PluginSource::Installed {
            digest: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        };
        snapshot.plugins.push(installed);
        let mut page = Live::page(snapshot, || rsx! { Extensions {} });
        assert!(page.html().contains("Installed by you"));
        assert!(!page.html().contains("Uninstall Notes?"));
        page.click("fc-btn--ghost fc-btn--sm");
        assert!(page.html().contains("Uninstall Notes?"));
        page.click("fc-btn--secondary fc-btn--sm");
        assert!(!page.html().contains("Uninstall Notes?"));
    }
}
