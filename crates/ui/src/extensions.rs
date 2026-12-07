//! The Extensions page: grants are a user operation in trusted chrome, and
//! panels are typed descriptions rendered here, never extension markup.
mod card;
mod install;
mod panel;
mod proposal;

use crate::{PageFrame, State, call, error::ErrorNotice};
use a206_core::{
    Command, ErrorReport, PluginSource, Reply,
    extension::{ToolSpec, UiEvent, View},
};
use card::ExtensionCard;
use fc_dioxus::prelude::*;
use install::InstallExtension;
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
    let state = use_context::<State>();
    let project = use_signal(String::new);
    let open = use_signal(|| None::<Open>);
    let view = use_signal(|| None::<View>);
    let failure = use_signal(|| None::<ErrorReport>);
    // Each request bumps the generation; only the latest reply is shown, so a
    // slow earlier reply cannot replace a newer panel.
    let generation = use_signal(|| 0_u64);
    let show = move |target: Open, event: Option<UiEvent>| {
        let (mut open, mut view, mut failure, mut generation) = (open, view, failure, generation);
        let project = Uuid::parse_str(&project()).ok();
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
    let plugins = state.data.read().plugins.clone();
    let proposals = state.data.read().extension_proposals.clone();
    rsx! { PageFrame { icon: IconName::Plus, kicker: "Workbench", title: "Extensions", description: "Install extensions, review their permissions and enable the tools you need.",
        Field { label: rsx! { "Project for extension panels" },
            NativeSelect { value: project(), onchange: { let mut project = project; move |v| project.set(v) },
                option { value: "", "No project" }
                for p in &state.data.read().projects { option { value: "{p.id}", "{p.name}" } }
            }
        }
        InstallExtension {}
        Proposals { proposals }
        GridAuto {
            for plugin in plugins {
                ExtensionCard { key: "{plugin.id}", plugin: plugin.clone(), onopen: move |target| show(target, None) }
            }
        }
        if let Some(target) = open() {
            Card { variant: CardVariant::Elevated,
                CardHeader { CardTitle { "{target.title}" } }
                CardBody {
                    if let Some(report) = failure() { ErrorNotice { report, title: "Extension failed".to_string() } }
                    if let Some(panel) = view() {
                        Nodes { nodes: panel.nodes, onpress: move |element| show(target.clone(), Some(UiEvent { element })) }
                    }
                }
            }
        }
        crate::skills::Skills {}
        crate::mcp::McpServers {}
    } }
}

/// Packages agents prepared; nothing when there are none.
#[component]
fn Proposals(proposals: Vec<a206_core::ExtensionProposal>) -> Element {
    if proposals.is_empty() {
        return rsx! {};
    }
    rsx! {
        section { aria_label: "Prepared by agents",
            h2 { "Prepared by agents" }
            Text { tone: TextTone::Muted, "Review what each package asks for. Nothing here runs or has any permission; installing one adds it disabled, with nothing granted." }
            GridAuto {
                for proposal in proposals {
                    ProposalCard { key: "{proposal.digest}", proposal: proposal.clone() }
                }
            }
        }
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

/// The tools a package offers agents; nothing when it offers none.
#[component]
fn AgentTools(tools: Vec<ToolSpec>) -> Element {
    if tools.is_empty() {
        return rsx! {};
    }
    rsx! {
        Text { overline: true, tone: TextTone::Muted, "Tools for agents" }
        List { divided: true,
            for tool in tools {
                ListItem { key: "{tool.name}", headline: rsx! { code { "{tool.name}" } }, supporting: rsx! { "{tool.description}" } }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proposal::Prepared;

    fn render(source: PluginSource) -> String {
        fn root(source: PluginSource) -> Element {
            rsx! { PackageSource { source } }
        }
        let mut dom = VirtualDom::new_with_props(root, source);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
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
}
