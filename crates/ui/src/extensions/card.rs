//! An installed or bundled extension: where it came from, what it may do,
//! the switches that enable and grant it, and its panels.
use super::{AgentTools, NetworkDestinations, Open, PackageSource, Version};
use crate::{State, audit::AuditFindings, dispatch};
use a206_core::{Capability, Command, PluginSource, PluginSummary};
use fc_dioxus::prelude::*;

/// The enable switch (`None`) or one capability's grant switch. Both are
/// user operations; the gateway rejects a grant the manifest did not request.
#[component]
fn ExtensionSwitch(extension: String, capability: Option<Capability>) -> Element {
    let state = use_context::<State>();
    let id = extension.clone();
    let checked = use_memo(move || {
        state
            .data
            .read()
            .plugin(&id)
            .is_some_and(|p| match capability {
                None => p.enabled,
                Some(capability) => p.granted.contains(&capability),
            })
    });
    let onchange = move |on: bool| {
        let command = match capability {
            None => Command::EnableExtension {
                extension: extension.clone(),
                enabled: on,
            },
            Some(capability) => {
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
                Command::GrantExtension {
                    extension: extension.clone(),
                    capabilities,
                }
            }
        };
        dispatch(state, command);
    };
    match capability {
        None => {
            rsx! { SwitchRow { label: rsx! { "Enabled" }, checked: ReadSignal::from(checked), onchange } }
        }
        Some(capability) => rsx! { SwitchRow { label: rsx! { "{capability.label()}" },
        hint: rsx! { "Requested by the extension; off until you allow it." }, checked: ReadSignal::from(checked), onchange } },
    }
}

#[component]
pub(super) fn ExtensionCard(plugin: PluginSummary, onopen: EventHandler<Open>) -> Element {
    let state = use_context::<State>();
    let mut confirm = use_signal(|| false);
    let id = plugin.id.clone();
    let enabled = plugin.enabled;
    rsx! { Card {
        CardHeader {
            CardTitle { "{plugin.name}" }
            CardSubtitle { "{plugin.description}" }
        }
        CardBody {
            Cluster {
                PackageSource { source: plugin.source.clone() }
                Version { version: plugin.version.clone() }
            }
            Text { tone: TextTone::Muted, code { "{plugin.id}" } }
            ExtensionSwitch { extension: id.clone(), capability: None }
            if plugin.capabilities.is_empty() {
                Text { tone: TextTone::Muted, "This extension requests no permissions." }
            } else {
                Text { overline: true, tone: TextTone::Muted, "Permissions" }
                for capability in plugin.capabilities.iter().copied() {
                    ExtensionSwitch { key: "{capability:?}", extension: id.clone(), capability: Some(capability) }
                }
                NetworkDestinations { hosts: plugin.hosts.clone() }
            }
            AgentTools { tools: plugin.tools.clone() }
            // Bundled extensions ship with the application; packages from
            // anyone else get the audit beside the switches that enable them.
            if plugin.source != PluginSource::Bundled { AuditFindings { report: a206_audit::plugin(&plugin) } }
        }
        if confirm() {
            CardBody { ConfirmUninstall { name: plugin.name.clone(), confirm,
                // Dispatched from the card, which stays mounted: a task the
                // prompt spawned would be dropped as the prompt closes.
                onconfirm: { let id = id.clone(); move |()| { confirm.set(false); dispatch(state, Command::UninstallExtension { extension: id.clone() }); } } } }
        }
        CardFooter {
            if matches!(plugin.source, PluginSource::Installed { .. }) {
                Button { variant: ButtonVariant::Ghost, onclick: move |_| confirm.set(true), "Uninstall" }
            }
            for panel in plugin.panels.clone() {
                {
                    let label = format!("Open {}", panel.title);
                    let target = Open { extension: id.clone(), panel: panel.id, title: panel.title };
                    rsx! { Button { key: "{target.panel}", variant: ButtonVariant::Secondary, availability: Availability::enabled_when(enabled),
                        onclick: move |_| onopen.call(target.clone()), "{label}" } }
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
    rsx! { Alert { title: rsx! { "Uninstall {name}?" }, "Its package and everything it stored are removed. Installing it again starts disabled, with nothing granted.",
        Button { variant: ButtonVariant::Danger, onclick: move |_| onconfirm.call(()), "Confirm uninstall" }
        Button { variant: ButtonVariant::Ghost, onclick: move |_| confirm.set(false), "Keep it" }
    } }
}
