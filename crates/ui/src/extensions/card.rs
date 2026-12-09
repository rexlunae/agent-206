//! An installed or bundled extension: where it came from, what it may do,
//! the switches that enable and grant it, and its panels.
use super::{AgentTools, AgentTriggers, NetworkDestinations, Open, PackageSource, Version};
use crate::{State, audit::AuditFindings, dispatch};
use a206_core::{Capability, Command, PluginSource, PluginSummary};
use fc_dioxus::prelude::*;

/// The enable switch for an extension, placed in its card header.
#[component]
fn EnableSwitch(extension: String, label_name: String) -> Element {
    let state = use_context::<State>();
    let id = extension.clone();
    let checked = use_memo(move || state.data.read().plugin(&id).is_some_and(|p| p.enabled));
    let accessible = AccessibleName::try_from(format!("Enable {label_name}"))
        .unwrap_or_else(|_| name!("Enable extension"));
    rsx! {
        Switch {
            label: ControlName::Named(accessible),
            checked: ReadSignal::from(checked),
            onchange: move |on: bool| {
                dispatch(
                    state,
                    Command::EnableExtension {
                        extension: extension.clone(),
                        enabled: on,
                    },
                );
            },
        }
    }
}

/// One capability's grant switch. A user operation; the gateway rejects a
/// grant the manifest did not request.
#[component]
fn CapabilitySwitch(extension: String, capability: Capability) -> Element {
    let state = use_context::<State>();
    let id = extension.clone();
    let checked = use_memo(move || {
        state
            .data
            .read()
            .plugin(&id)
            .is_some_and(|p| p.granted.contains(&capability))
    });
    let onchange = move |on: bool| {
        let Some(mut capabilities) = state
            .data
            .read()
            .plugin(&extension)
            .map(|p| p.granted.clone())
        else {
            return;
        };
        if on {
            capabilities.insert(capability);
        } else {
            capabilities.remove(&capability);
        }
        dispatch(
            state,
            Command::GrantExtension {
                extension: extension.clone(),
                capabilities,
            },
        );
    };
    rsx! {
        SwitchRow {
            label: rsx! { "{capability.label()}" },
            checked: ReadSignal::from(checked),
            onchange,
        }
    }
}

#[component]
pub(super) fn ExtensionCard(plugin: PluginSummary, onopen: EventHandler<Open>) -> Element {
    let state = use_context::<State>();
    let mut confirm = use_signal(|| false);
    let id = plugin.id.clone();
    let enabled = plugin.enabled;
    let granted_count = plugin
        .capabilities
        .iter()
        .filter(|c| plugin.granted.contains(c))
        .count();
    let total_caps = plugin.capabilities.len();
    let installed = matches!(plugin.source, PluginSource::Installed { .. });
    let has_footer = installed || !plugin.panels.is_empty();

    rsx! { Card {
        CardHeader {
            CardHeading {
                CardTitle { "{plugin.name}" }
                CardSubtitle { "{plugin.description}" }
                Cluster { gap: ClusterGap::S2,
                    if enabled {
                        Badge { tone: BadgeTone::Success, dot: true, "Enabled" }
                    } else {
                        Badge { tone: BadgeTone::Neutral, "Disabled" }
                    }
                    PackageSource { source: plugin.source.clone() }
                    Version { version: plugin.version.clone() }
                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, code { class: "a206-extension-id", "{plugin.id}" } }
                }
            }
            EnableSwitch { extension: id.clone(), label_name: plugin.name.clone() }
        }
        CardBody {
            Stack { gap: StackGap::S3,
                if plugin.capabilities.is_empty() {
                    Text { tone: TextTone::Muted, "Requests no permissions." }
                } else {
                    Stack { gap: StackGap::S1,
                        Text { overline: true, tone: TextTone::Muted, "Permissions · {granted_count} of {total_caps} granted (off until you allow them)" }
                        for capability in plugin.capabilities.iter().copied() {
                            CapabilitySwitch { key: "{capability:?}", extension: id.clone(), capability }
                        }
                        NetworkDestinations { hosts: plugin.hosts.clone() }
                    }
                }
                AgentTools { tools: plugin.tools.clone() }
                AgentTriggers { triggers: plugin.triggers.clone() }
                // Bundled extensions ship with the application; packages from
                // anyone else get the audit beside the switches that enable them.
                if plugin.source != PluginSource::Bundled {
                    AuditFindings { report: a206_audit::plugin(&plugin) }
                }
            }
        }
        if confirm() {
            CardBody {
                ConfirmUninstall {
                    name: plugin.name.clone(),
                    confirm,
                    // Dispatched from the card, which stays mounted: a task the
                    // prompt spawned would be dropped as the prompt closes.
                    onconfirm: {
                        let id = id.clone();
                        move |()| {
                            confirm.set(false);
                            dispatch(state, Command::UninstallExtension { extension: id.clone() });
                        }
                    },
                }
            }
        }
        if has_footer {
            CardFooter { divided: true,
                for panel in plugin.panels.clone() {
                    {
                        let label = format!("Open {}", panel.title);
                        let target = Open { extension: id.clone(), panel: panel.id, title: panel.title };
                        rsx! {
                            Button {
                                key: "{target.panel}",
                                size: ButtonSize::Sm,
                                variant: ButtonVariant::Secondary,
                                aria_haspopup: "dialog",
                                availability: Availability::enabled_when(enabled),
                                onclick: move |_| onopen.call(target.clone()),
                                "{label}"
                            }
                        }
                    }
                }
                if installed {
                    Button {
                        size: ButtonSize::Sm,
                        variant: ButtonVariant::Ghost,
                        onclick: move |_| confirm.set(true),
                        Icon { name: IconName::Trash, size: IconSize::Sm } "Uninstall"
                    }
                }
            }
        }
    } }
}

/// Uninstalling removes the package and its data, so it asks first. The card
/// runs `onconfirm`, since this prompt is gone before a task it started runs.
#[component]
fn ConfirmUninstall(name: String, confirm: Signal<bool>, onconfirm: EventHandler<()>) -> Element {
    let mut confirm = confirm;
    rsx! {
        Alert {
            tone: AlertTone::Danger,
            title: rsx! { "Uninstall {name}?" },
            actions: rsx! {
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Danger, onclick: move |_| onconfirm.call(()), "Confirm uninstall" }
                Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, onclick: move |_| confirm.set(false), "Keep it" }
            },
            "Its package and everything it stored are removed. Installing it again starts disabled, with nothing granted."
        }
    }
}
