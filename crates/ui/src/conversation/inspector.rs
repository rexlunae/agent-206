//! The details beside a conversation: usage, engine and grants, context,
//! budgets and delegation. The composer's details popover shows the parts
//! that split view, which has no inspector, still needs.
use crate::{State, dispatch, use_snapshot, use_thread};
use a206_core::{
    Capability, CodingBackend, Command, InstructionStatus, ModelInfo, RunState, Thread,
};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;
mod facts;
pub(super) use facts::ThreadFacts;

#[component]
pub(super) fn Inspector(thread: Thread) -> Element {
    let models = use_snapshot(|snapshot| snapshot.models().cloned().collect::<Vec<_>>());
    let id = thread.id;
    rsx! { Stack { tag: HtmlTag::Aside, class: "a206-inspector", aria_label: "Conversation details",
        h3 { "Conversation details" }
        ThreadFacts { thread: thread.clone() }
        BackendControls { thread: thread.clone() }
        if thread.backend == CodingBackend::Native {
            Stack { key: "{id}",
                Divider {}
                crate::budgets::RunBudgets { thread: id }
                Divider {}
                crate::tools::ToolPermissions { thread: id }
            }
        }
        Divider {}
        crate::subagents::Subagents { thread: id }
        Divider {}
        h3 { "Subagent models" }
        Text { tone: TextTone::Muted, "Choose which models this conversation may delegate to." }
        if models.read().is_empty() { Text { tone: TextTone::Muted, mono: true, "Connect a provider to discover models." } }
        for model in models.read().iter() {
            SubagentModel { key: "{model.key.provider}:{model.key.model}", thread: id, model: model.clone() }
        }
        if !thread.subagent_models.is_empty() {
            crate::profiles::Delegate { thread: id }
            crate::teams::StartTeam { thread: id }
        }
    } }
}

/// Whether this conversation may delegate to `model`.
#[component]
fn SubagentModel(thread: Uuid, model: ModelInfo) -> Element {
    let state = use_context::<State>();
    let connection = model.key.provider;
    let provider = use_snapshot(move |snapshot| {
        snapshot
            .provider(connection)
            .map(|p| p.label.clone())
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
    if on { CheckState::On } else { CheckState::Off }
}

/// The coding-agent backend and the tools it is granted.
#[component]
pub(super) fn BackendControls(thread: Thread) -> Element {
    let state = use_context::<State>();
    let id = thread.id;
    let selected = use_thread(id, |t| t.backend.label().to_owned());
    // Native, and each external backend the settings configure.
    let options = use_snapshot(|snapshot| {
        CodingBackend::ALL
            .into_iter()
            .filter(|kind| {
                *kind == CodingBackend::Native
                    || snapshot.settings.backends.iter().any(|b| b.kind == *kind)
            })
            .map(|kind| SelectChoice::new(kind.label(), kind.label()))
            .collect::<Vec<_>>()
    })();
    let availability = if thread.state == RunState::Running || thread.parent.is_some() {
        Availability::Disabled
    } else {
        Availability::Enabled
    };
    let grants = thread.grant.capabilities.clone();
    rsx! { Stack {
        h3 { "Agent engine" }
        Select { label: name!("Coding-agent backend"), value: ReadSignal::from(selected), options, availability,
            // A grant the new backend cannot be held to is dropped, not refused.
            onchange: move |value: String| { if let Some(backend) = CodingBackend::ALL.into_iter().find(|kind| kind.label() == value) { dispatch(state, Command::SetBackend { thread: id, backend, capabilities: grants.iter().copied().filter(|c| backend.grantable().contains(c)).collect() }); } }
        }
        LinkButton { variant: ButtonVariant::Ghost, size: ButtonSize::Sm, href: crate::route::Route::Providers {}.to_string(), "Manage connections" }
        if thread.backend == CodingBackend::Native {
            Text { tone: TextTone::Muted, "Tools are off until you grant them here, and each tool still needs your permission in this conversation. The mode limits what can be granted here." }
        } else {
            Text { tone: TextTone::Muted, "Project tools are off until you grant them. External subagents and direct network access are disabled." }
        }
        if thread.project.is_none() { Text { tone: TextTone::Muted, "Open a project coordinator to grant workspace and git tools." } }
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
    if allowed {
        capabilities.insert(capability);
        match capability {
            Capability::WriteWorkspace => {
                capabilities.insert(Capability::ReadWorkspace);
            }
            Capability::GitWrite => {
                capabilities.insert(Capability::GitRead);
            }
            _ => {}
        }
    } else {
        capabilities.remove(&capability);
        match capability {
            Capability::ReadWorkspace => {
                capabilities.remove(&Capability::WriteWorkspace);
                capabilities.remove(&Capability::Execute);
            }
            Capability::GitRead => {
                capabilities.remove(&Capability::GitWrite);
            }
            _ => {}
        }
    }
    capabilities
}

/// One tool grant of a conversation's backend.
#[component]
fn BackendGrant(thread: Uuid, capability: Capability) -> Element {
    let state = use_context::<State>();
    let granted = use_thread(thread, move |t| t.grant.capabilities.contains(&capability));
    let checked = use_memo(move || check_state(granted().unwrap_or(false)));
    let enabled = use_thread(thread, move |t| {
        (t.project.is_some() || capability == Capability::Network)
            && t.parent.is_none()
            && t.state != RunState::Running
            && t.mode.ceiling().contains(&capability)
    })()
    .unwrap_or(false);
    let label = capability.label();
    rsx! { Checkbox { label: rsx! { "{label}" }, checked: ReadSignal::from(checked), availability: if enabled { Availability::Enabled } else { Availability::Disabled }, onchange: move |allowed| {
        let current = state.data.read().thread(thread).map(|t| (t.backend, t.grant.capabilities.clone()));
        if let Some((backend, capabilities)) = current {
            dispatch(state, Command::SetBackend { thread, backend, capabilities: regranted(capabilities, capability, allowed) });
        }
    } } }
}

/// Compaction and the project instruction files of the latest run.
#[component]
pub(super) fn ContextControls(thread: Thread) -> Element {
    let state = use_context::<State>();
    let id = thread.id;
    let native = thread.backend == CodingBackend::Native;
    // Read from the snapshot: the parts around a transcript are given the
    // conversation without its messages.
    let summaries = use_thread(id, |t| {
        t.messages.iter().filter(|m| m.compaction.is_some()).count()
    })()
    .unwrap_or_default();
    let availability = if native && thread.state != RunState::Running && thread.model.is_some() {
        Availability::Enabled
    } else {
        Availability::Disabled
    };
    rsx! { Stack {
        strong { "Context" }
        if native {
            Text { tone: TextTone::Muted,
                {format!("Earlier messages are summarized automatically when a request uses more than {}% of the context limit the model's API reports. With no reported limit, only you can compact.", a206_core::COMPACTION_THRESHOLD_PERCENT)}
            }
            p { class: "a206-fact-note", {format!("{summaries} summaries in this conversation")} }
            Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, availability,
                title: "Summarize all but the latest turn, or all but the latest turn's request and last two steps, with this conversation's model",
                onclick: move |_| dispatch(state, Command::CompactThread { thread: id }),
                "Compact earlier messages"
            }
        }
        strong { "Project instructions" }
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
