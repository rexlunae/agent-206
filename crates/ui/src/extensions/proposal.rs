//! Packages an agent prepared, waiting for the user to install or dismiss.
use super::{AgentTools, NetworkDestinations, PackageDigest, Version};
use crate::{State, audit::AuditFindings, dispatch};
use a206_core::{Command, ExtensionProposal};
use fc_dioxus::prelude::*;

/// A package an agent prepared. Its text is the package author's; the badges,
/// provenance and buttons are trusted chrome that a package cannot style.
#[component]
pub(super) fn ProposalCard(proposal: ExtensionProposal) -> Element {
    let state = use_context::<State>();
    let summary = &proposal.summary;
    let (conversation, replaces) = {
        let data = state.data.read();
        let conversation = data.thread(proposal.thread).map(|t| t.title.clone());
        let replaces = data.plugin(&summary.id).cloned();
        (conversation, replaces)
    };
    let digest = proposal.digest.clone();
    rsx! { Card { variant: CardVariant::Subtle,
        CardHeader {
            CardTitle { "{summary.name}" }
            CardSubtitle { "{summary.description}" }
        }
        CardBody {
            Cluster {
                Prepared { digest: proposal.digest.clone() }
                Version { version: summary.version.clone() }
            }
            Text { tone: TextTone::Muted, code { "{summary.id}" } }
            match conversation {
                Some(title) => rsx! { Cluster { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "From the conversation" } LinkButton { size: ButtonSize::Sm, variant: ButtonVariant::Ghost, href: crate::Route::Chat { id: proposal.thread, split: None, message: None }.to_string(), "{title}" } } },
                None => rsx! { Text { tone: TextTone::Muted, "From a conversation that no longer exists." } },
            }
            if let Some(installed) = replaces {
                Alert { title: rsx! { "Replaces {installed.name} {installed.version}" }, "Installing this update disables the extension and removes every permission you granted it." }
            }
            if summary.capabilities.is_empty() {
                Text { tone: TextTone::Muted, "It requests no permissions." }
            } else {
                Text { overline: true, tone: TextTone::Muted, "Permissions it will ask for" }
                List { divided: true,
                    for capability in summary.capabilities.iter() {
                        ListItem { key: "{capability:?}", headline: rsx! { "{capability.label()}" } }
                    }
                }
                NetworkDestinations { hosts: summary.hosts.clone() }
            }
            AgentTools { tools: summary.tools.clone() }
            AuditFindings { report: a206_audit::plugin(summary) }
        }
        CardFooter {
            Button { variant: ButtonVariant::Primary, onclick: { let digest = digest.clone(); move |_| dispatch(state, Command::InstallProposal { digest: digest.clone() }) }, "Install" }
            Button { variant: ButtonVariant::Ghost, onclick: move |_| dispatch(state, Command::DismissProposal { digest: digest.clone() }), "Dismiss" }
        }
    } }
}

/// Marks a package as an agent's, with its digest, so it cannot pass for a
/// bundled or user-installed extension by its name.
#[component]
pub(super) fn Prepared(digest: String) -> Element {
    rsx! {
        Badge { tone: BadgeTone::Warning, "Prepared by an agent" }
        PackageDigest { origin: "prepared", digest }
    }
}
