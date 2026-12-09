//! Packages an agent prepared, waiting for the user to install or dismiss.
use super::{AgentTools, AgentTriggers, NetworkDestinations, PackageDigest, Version};
use crate::{State, audit::AuditFindings, dispatch, use_snapshot};
use a206_core::{Command, ExtensionProposal};
use fc_dioxus::prelude::*;

/// A package an agent prepared. Its text is the package author's; the badges,
/// provenance and buttons are trusted chrome that a package cannot style.
#[component]
pub(super) fn ProposalCard(proposal: ExtensionProposal) -> Element {
    let state = use_context::<State>();
    let summary = &proposal.summary;
    let thread_id = proposal.thread;
    let plugin_id = summary.id.clone();
    let context = use_snapshot(move |data| {
        let conversation = data.thread(thread_id).map(|t| t.title.clone());
        let replaces = data
            .plugin(&plugin_id)
            .map(|installed| (installed.name.clone(), installed.version.clone()));
        (conversation, replaces)
    });
    let (conversation, replaces) = context.read().clone();
    let digest = proposal.digest.clone();
    rsx! { Card { variant: CardVariant::Subtle,
        CardHeader {
            CardHeading {
                CardTitle { "{summary.name}" }
                CardSubtitle { "{summary.description}" }
                Cluster { gap: ClusterGap::S2,
                    Prepared { digest: proposal.digest.clone() }
                    Version { version: summary.version.clone() }
                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, code { class: "a206-extension-id", "{summary.id}" } }
                }
            }
        }
        CardBody {
            Stack { gap: StackGap::S3,
                match conversation {
                    Some(title) => rsx! {
                        Cluster { gap: ClusterGap::S2,
                            Text { tag: HtmlTag::Span, tone: TextTone::Muted, "From the conversation" }
                            LinkButton {
                                size: ButtonSize::Sm,
                                variant: ButtonVariant::Ghost,
                                href: crate::Route::Chat { id: proposal.thread, split: None, message: None }.to_string(),
                                "{title}"
                            }
                        }
                    },
                    None => rsx! { Text { tone: TextTone::Muted, "From a conversation that no longer exists." } },
                }
                if let Some((installed_name, installed_version)) = replaces {
                    Alert {
                        tone: AlertTone::Warning,
                        title: rsx! { "Replaces {installed_name} {installed_version}" },
                        "Installing this update disables the extension and removes every permission you granted it."
                    }
                }
                if summary.capabilities.is_empty() {
                    Text { tone: TextTone::Muted, "Requests no permissions." }
                } else {
                    Stack { gap: StackGap::S2,
                        Text { overline: true, tone: TextTone::Muted, "Permissions it will ask for" }
                        Cluster { gap: ClusterGap::S2,
                            for capability in summary.capabilities.iter() {
                                Badge { key: "{capability:?}", tone: BadgeTone::Info, "{capability.label()}" }
                            }
                        }
                        NetworkDestinations { hosts: summary.hosts.clone() }
                    }
                }
                AgentTools { tools: summary.tools.clone() }
                AgentTriggers { triggers: summary.triggers.clone() }
                AuditFindings { report: a206_audit::plugin(summary) }
            }
        }
        CardFooter { divided: true,
            Button {
                size: ButtonSize::Sm,
                variant: ButtonVariant::Primary,
                onclick: {
                    let digest = digest.clone();
                    move |_| dispatch(state, Command::InstallProposal { digest: digest.clone() })
                },
                "Install"
            }
            Button {
                size: ButtonSize::Sm,
                variant: ButtonVariant::Ghost,
                onclick: move |_| dispatch(state, Command::DismissProposal { digest: digest.clone() }),
                "Dismiss"
            }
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
