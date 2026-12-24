//! A conversation's details, in a dialog over it, as sections that open one
//! at a time: usage and cost, context, the engine and its grants, tools, run
//! limits and delegation.
use super::Details;
use crate::{State, dispatch, use_snapshot, use_thread};
use a206_core::{Capability, CodingBackend, Command, InstructionStatus, ModelInfo, Thread};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;
mod facts;

/// The dialog: what `thread` runs on at a glance, then its sections. It
/// stays in the page while closed, so closing it is the platform's own and
/// focus goes back to the control that opened it; closed, it holds nothing
/// and reads nothing. A command it runs that the gateway refuses says why
/// inside it, where the reader is.
#[component]
pub(super) fn Inspector(thread: Option<Thread>) -> Element {
    let mut state = use_context::<State>();
    let Details {
        mut open,
        mut expanded,
    } = Details::use_shared();
    let all = expanded();
    let shown = thread.is_some();
    rsx! { Dialog { open: shown, onclose: move |_| open.set(None), size: DialogSize::Xl, scrollable: true,
        title: rsx! { "Conversation details" },
        description: thread.as_ref().map(|thread| rsx! { "{thread.title}" }),
        close_label: name!("Close details"),
        footer: shown.then(|| rsx! {
            Button { variant: ButtonVariant::Ghost, onclick: move |_| expanded.set(!all),
                Icon { name: if all { IconName::Minus } else { IconName::Maximize }, size: IconSize::Sm }
                if all { "Close every section" } else { "Open every section" }
            }
            Button { variant: ButtonVariant::Primary, onclick: move |_| open.set(None), "Done" }
        }),
        if shown && let Some(report) = state.error.read().clone() {
            crate::error::ErrorNotice { report, title: "Command not run".to_string(), dismiss: move |_| state.error.set(None) }
        }
        if let Some(thread) = thread {
            Sections { key: "{thread.id}", thread }
        }
    } }
}

/// A conversation's details: an overview that is always shown, and one
/// section per subject.
#[component]
pub(super) fn Sections(thread: Thread) -> Element {
    let id = thread.id;
    let native = thread.backend == CodingBackend::Native;
    let grants = match thread.grant.capabilities.len() {
        0 => None,
        count => Some(format!("{count} on")),
    };
    let agent_id = thread.agent.as_ref().map(|a| a.id.clone());
    let agent_for_count = agent_id.clone();
    let folders_hint = use_snapshot(move |snapshot| {
        let at = crate::catalogs::now();
        let count = snapshot
            .settings
            .folder_grants
            .iter()
            .filter(|grant| {
                crate::folders::grant_applies_to_thread(grant, id, agent_for_count.as_deref(), at)
            })
            .count();
        match count {
            0 => None,
            1 => Some("1 folder".to_owned()),
            count => Some(format!("{count} folders")),
        }
    })();
    let instructions = match thread.instructions.len() {
        0 => None,
        1 => Some("1 instruction file".to_owned()),
        count => Some(format!("{count} instruction files")),
    };
    let delegation = match thread.subagent_models.len() {
        0 => None,
        1 => Some("1 model allowed".to_owned()),
        count => Some(format!("{count} models allowed")),
    };
    rsx! {
        facts::Overview { thread: thread.clone() }
        Divider {}
        Section { icon: IconName::Info, title: "Usage and cost", open: true,
            facts::Usage { thread: thread.clone() }
        }
        Section { icon: IconName::File, title: "Context", hint: instructions,
            facts::ContextWindow { thread: thread.clone() }
            ContextControls { thread: thread.clone() }
        }
        Section { icon: IconName::Lock, title: "Engine and grants", hint: grants,
            BackendControls { thread: thread.clone() }
        }
        Section { icon: IconName::Folder, title: "Folders", hint: folders_hint,
            crate::folders::ConversationFolders { thread: id, agent: agent_id }
        }
        if native {
            Section { icon: IconName::Terminal, title: "Tools",
                crate::tools::ToolPermissions { thread: id }
            }
            Section { icon: IconName::Clock, title: "Run limits",
                crate::budgets::RunBudgets { key: "{id}", thread: id }
            }
        }
        Section { icon: IconName::User, title: "Delegation", hint: delegation,
            Delegation { thread: id, delegates: !thread.subagent_models.is_empty() }
        }
    }
}

/// One section of the details. Closed, it holds nothing: what is inside is
/// built when the section first opens, so a closed section reads nothing and
/// asks the gateway for nothing. Once built it stays, open or closed, so a
/// field being edited keeps its text when every section is opened or closed
/// at once.
#[component]
fn Section(
    icon: IconName,
    title: &'static str,
    /// What is inside, in a few words, shown beside the title.
    #[props(default)]
    hint: Option<String>,
    /// Whether the section is open before anyone asks.
    #[props(default)]
    open: bool,
    children: Element,
) -> Element {
    // "Open every section" changes what this asks of its disclosure, which
    // opens or closes in place and keeps what the reader did until then.
    let wanted = open || (Details::use_shared().expanded)();
    let mut opened = use_signal(|| false);
    let mut built = use_hook(|| CopyValue::new(false));
    if wanted || opened() {
        built.set(true);
    }
    rsx! { Disclosure { open: wanted, hint: hint.map(|hint| rsx! { "{hint}" }),
        onopenchange: move |now: bool| if now && !*opened.peek() { opened.set(true); },
        summary: rsx! {
            Cluster { tag: HtmlTag::Span, inline: true, gap: ClusterGap::S2, Icon { name: icon, size: IconSize::Sm } "{title}" }
        },
        if *built.peek() { Stack { {children} } }
    } }
}

/// The conversation's subagents, the models it may delegate to and, once it
/// may delegate, the profiles and teams it can start.
#[component]
fn Delegation(thread: Uuid, delegates: bool) -> Element {
    let models = use_snapshot(|snapshot| snapshot.models().cloned().collect::<Vec<_>>());
    rsx! {
        crate::subagents::Subagents { thread }
        Stack {
            Text { tag: HtmlTag::H3, type_role: Some(TypeRole::Label), "Subagent models" }
            Text { tone: TextTone::Muted, "Choose which models this conversation may delegate to." }
            if models.read().is_empty() { Text { tone: TextTone::Muted, mono: true, "Connect a provider to discover models." } }
            for model in models.read().iter() {
                SubagentModel { key: "{model.key.provider}:{model.key.model}", thread, model: model.clone() }
            }
        }
        if delegates {
            crate::profiles::Delegate { thread }
            crate::teams::StartTeam { thread }
        }
    }
}

/// Whether this conversation may delegate to `model`.
#[component]
fn SubagentModel(thread: Uuid, model: ModelInfo) -> Element {
    let state = use_context::<State>();
    let connection = model.key.provider;
    let provider = use_snapshot(move |snapshot| {
        snapshot
            .provider(connection)
            .map(|p| crate::shared_providers::named(p, p.label.clone()))
            .unwrap_or_else(|| "Unavailable connection".into())
    })();
    let observed = model.key.clone();
    let checked = use_thread(thread, move |t| t.subagent_models.contains(&observed));
    let checked = use_memo(move || check_state(checked().unwrap_or(false)));
    rsx! { Checkbox { label: rsx! { "{provider} · {model.name}" }, checked: ReadSignal::from(checked),
        onchange: move |allowed| dispatch(state, Command::SetSubagentModel { id: thread, model: model.key.clone(), allowed })
    } }
}

fn check_state(on: bool) -> CheckState {
    CheckState::from(on)
}

/// The coding-agent backend and the tools it is granted.
#[component]
fn BackendControls(thread: Thread) -> Element {
    let state = use_context::<State>();
    let id = thread.id;
    let selected = use_thread(id, |t| match (&t.backend, &t.acp_agent) {
        (CodingBackend::Acp, Some(agent)) => format!("acp:{agent}"),
        (backend, _) => backend.label().to_owned(),
    });
    // Native, each external backend the settings configure, and each
    // configured ACP agent by name.
    let options = use_snapshot(|snapshot| {
        let mut options: Vec<_> = CodingBackend::ALL
            .into_iter()
            .filter(|kind| {
                *kind == CodingBackend::Native
                    || (*kind != CodingBackend::Acp
                        && snapshot.settings.backends.iter().any(|b| b.kind == *kind))
            })
            .map(|kind| SelectChoice::new(kind.label(), kind.label()))
            .collect();
        options.extend(
            snapshot
                .settings
                .backends
                .iter()
                .filter_map(|b| b.agent.as_ref())
                .map(|agent| SelectChoice::new(format!("acp:{}", agent.id), agent.label.clone())),
        );
        options
    })();
    let availability =
        Availability::enabled_when(!(thread.state.is_active() || thread.parent.is_some()));
    let grants = thread.grant.capabilities.clone();
    let mode_defaults = use_snapshot(move |s| s.settings.default_capabilities_for(thread.mode))();
    let grantable_defaults: BTreeSet<Capability> = mode_defaults
        .into_iter()
        .filter(|c| thread.backend.grantable().contains(c))
        .collect();
    let eligible_defaults: BTreeSet<Capability> = grantable_defaults
        .iter()
        .copied()
        .filter(|c| thread.project.is_some() || !c.toward_project())
        .collect();
    let defaults_need_project = !grantable_defaults.is_empty() && eligible_defaults.is_empty();
    rsx! { Stack {
        Select { label: name!("Coding-agent backend"), value: ReadSignal::from(selected), options, availability,
            // A grant the new backend cannot be held to is dropped, not refused.
            onchange: move |value: String| {
                let keep = |backend: CodingBackend| grants.iter().copied().filter(|c| backend.grantable().contains(c)).collect();
                if let Some(agent) = value.strip_prefix("acp:") {
                    dispatch(state, Command::SetAcpAgent { thread: id, agent: agent.to_owned(), capabilities: keep(CodingBackend::Acp) });
                } else if let Some(backend) = CodingBackend::ALL.into_iter().find(|kind| kind.label() == value) {
                    dispatch(state, Command::SetBackend { thread: id, backend, capabilities: keep(backend) });
                }
            }
        }
        Button { id: "inspector-manage-connections", variant: ButtonVariant::Ghost, size: ButtonSize::Sm, aria_haspopup: "dialog",
            onclick: move |_| {
                if let Some(overlays) = try_consume_context::<crate::overlays::Overlays>() {
                    overlays.open_settings(crate::overlays::SettingsSection::Connections);
                } else {
                    state.navigator.push(crate::route::Route::Providers {});
                }
            },
            "Manage connections"
        }
        if thread.backend == CodingBackend::Native {
            Text { tone: TextTone::Muted, "Tools are off until you grant them here, and each tool still needs your permission in this conversation. The mode limits what can be granted here." }
        } else {
            Text { tone: TextTone::Muted, "Project tools are off until you grant them. External subagents and direct network access are disabled." }
        }
        if thread.project.is_none() { Text { tone: TextTone::Muted, "Open a project coordinator to grant workspace and git tools." } }
        Cluster {
            Button {
                id: "inspector-apply-mode-defaults",
                variant: ButtonVariant::Secondary,
                size: ButtonSize::Sm,
                availability: Availability::enabled_when(
                    !(thread.state.is_active()
                        || thread.parent.is_some()
                        || defaults_need_project),
                ),
                onclick: move |_| {
                    let info = {
                        let snap = state.data.read();
                        snap.thread(id).map(|t| {
                            let defaults = snap.settings.default_capabilities_for(t.mode);
                            let allowed: BTreeSet<Capability> = defaults
                                .into_iter()
                                .filter(|c| t.backend.grantable().contains(c))
                                .filter(|c| t.project.is_some() || !c.toward_project())
                                .collect();
                            (t.backend, t.acp_agent.clone(), allowed)
                        })
                    };
                    if let Some((backend, agent, capabilities)) = info {
                        match (backend, agent) {
                            (CodingBackend::Acp, Some(agent)) => dispatch(state, Command::SetAcpAgent { thread: id, agent, capabilities }),
                            (backend, _) => dispatch(state, Command::SetBackend { thread: id, backend, capabilities }),
                        }
                    }
                },
                "Apply {thread.mode.label()} defaults"
            }
        }
        for capability in thread.backend.grantable().iter().copied() {
            BackendGrant { key: "{capability:?}", thread: id, capability }
        }
    } }
}

/// `capabilities` with `capability` granted or withdrawn. Writing needs
/// reading: granting a write grant adds its read grant, and withdrawing a read
/// grant withdraws what depends on it.
fn regranted(
    mut capabilities: BTreeSet<Capability>,
    capability: Capability,
    allowed: bool,
) -> BTreeSet<Capability> {
    capability.toggle_in(&mut capabilities, allowed);
    capabilities
}

/// One tool grant of a conversation's backend.
#[component]
fn BackendGrant(thread: Uuid, capability: Capability) -> Element {
    let state = use_context::<State>();
    let granted = use_thread(thread, move |t| t.grant.capabilities.contains(&capability));
    let checked = use_memo(move || check_state(granted().unwrap_or(false)));
    let enabled = use_thread(thread, move |t| {
        (t.project.is_some() || !capability.toward_project())
            && t.parent.is_none()
            && !t.state.is_active()
            && t.mode.ceiling().contains(&capability)
    })()
    .unwrap_or(false);
    let label = capability.label();
    rsx! { Checkbox { label: rsx! { "{label}" }, checked: ReadSignal::from(checked), availability: Availability::enabled_when(enabled), onchange: move |allowed| {
        let current = state.data.read().thread(thread).map(|t| {
            let editable: BTreeSet<Capability> = t
                .grant
                .capabilities
                .iter()
                .copied()
                .filter(|c| t.backend.grantable().contains(c))
                .filter(|c| t.project.is_some() || !c.toward_project())
                .collect();
            (t.backend, t.acp_agent.clone(), editable)
        });
        if let Some((backend, agent, capabilities)) = current {
            let capabilities = regranted(capabilities, capability, allowed);
            match (backend, agent) {
                (CodingBackend::Acp, Some(agent)) => dispatch(state, Command::SetAcpAgent { thread, agent, capabilities }),
                (backend, _) => dispatch(state, Command::SetBackend { thread, backend, capabilities }),
            }
        }
    } } }
}

/// Compaction and the project instruction files of the latest run.
#[component]
fn ContextControls(thread: Thread) -> Element {
    let state = use_context::<State>();
    let id = thread.id;
    let native = thread.backend == CodingBackend::Native;
    // Read from the snapshot: the parts around a transcript are given the
    // conversation without its messages.
    let summaries = use_thread(id, |t| {
        t.messages.iter().filter(|m| m.compaction.is_some()).count()
    })()
    .unwrap_or_default();
    let availability =
        Availability::enabled_when(native && !thread.state.is_active() && thread.model.is_some());
    rsx! { Stack {
        if native {
            Text { tone: TextTone::Muted,
                {format!("Earlier messages are summarized automatically when a request uses more than {}% of the context limit the model's API reports. With no reported limit, only you can compact.", a206_core::COMPACTION_THRESHOLD_PERCENT)}
            }
            Text { tone: TextTone::Muted, type_role: Some(TypeRole::BodySmall), {format!("{summaries} summaries in this conversation")} }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, availability,
                title: "Summarize all but the latest turn, or all but the latest turn's request and last two steps, with this conversation's model",
                onclick: move |_| dispatch(state, Command::CompactThread { thread: id }),
                "Compact earlier messages"
            }
        }
        Text { tag: HtmlTag::H3, type_role: Some(TypeRole::Label), "Project instructions" }
        if thread.instructions.is_empty() {
            Text { tag: HtmlTag::Span, tone: TextTone::Muted, "None loaded by the latest run" }
        }
        for file in &thread.instructions {
            Cluster { key: "{file.path}",
                Badge { tone: match file.status { InstructionStatus::Included => BadgeTone::Success, InstructionStatus::Truncated => BadgeTone::Warning, InstructionStatus::Skipped => BadgeTone::Neutral },
                    {match file.status { InstructionStatus::Included => "Included", InstructionStatus::Truncated => "Truncated", InstructionStatus::Skipped => "Skipped" }}
                }
                span { "{file.path}" }
                Text { tag: HtmlTag::Span, tone: TextTone::Muted, {format!("{} bytes", file.bytes)} }
                if let Some(report) = &file.error { Text { tag: HtmlTag::Span, tone: TextTone::Muted, "{report.message}" } }
            }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_grants_bring_their_read_grant_and_reads_take_their_writes() {
        let granted = regranted(BTreeSet::new(), Capability::WriteWorkspace, true);
        assert!(granted.contains(&Capability::ReadWorkspace), "{granted:?}");
        let granted = regranted(granted, Capability::Execute, true);
        let withdrawn = regranted(granted, Capability::ReadWorkspace, false);
        assert!(withdrawn.is_empty(), "{withdrawn:?}");
        let git = regranted(BTreeSet::new(), Capability::GitWrite, true);
        assert_eq!(
            git,
            BTreeSet::from([Capability::GitRead, Capability::GitWrite])
        );
        assert!(regranted(git.clone(), Capability::GitRead, false).is_empty());
        // Withdrawing a write grant leaves its read grant.
        assert_eq!(
            regranted(git, Capability::GitWrite, false),
            BTreeSet::from([Capability::GitRead])
        );
    }
}
