//! The details beside a conversation, as sections that open one at a time:
//! usage and cost, context, the engine and its grants, tools, run limits and
//! delegation. The composer's popover shows the same sections in split view,
//! which has no pane.
use super::Details;
use crate::{State, dispatch, use_snapshot, use_thread};
use a206_core::{
    Capability, CodingBackend, Command, InstructionStatus, ModelInfo, RunState, Thread,
};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;
mod facts;

/// The pane: what the conversation runs on at a glance, then its sections.
#[component]
pub(super) fn Inspector(thread: Thread) -> Element {
    let Details {
        mut open,
        mut expanded,
    } = Details::use_shared();
    let all = expanded();
    rsx! { aside { class: "a206-inspector", id: "conversation-details", aria_label: "Conversation details",
        header { class: "a206-inspector-head",
            h2 { class: "a206-inspector-title", "Details" }
            IconButton { icon: if all { IconName::Minus } else { IconName::Maximize },
                label: if all { name!("Close every section") } else { name!("Open every section") },
                title: if all { "Close every section" } else { "Open every section" },
                size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                onclick: move |_| expanded.set(!all),
            }
            IconButton { icon: IconName::Close, label: name!("Close details"), title: "Close details",
                size: ButtonSize::Sm, variant: ButtonVariant::Ghost,
                onclick: move |_| open.set(false),
            }
        }
        div { class: "a206-inspector-scroll", Sections { thread } }
    } }
}

/// A conversation's details: an overview that is always shown, and one
/// section per subject.
#[component]
pub(super) fn Sections(thread: Thread) -> Element {
    let expanded = Details::use_shared().expanded;
    let id = thread.id;
    let native = thread.backend == CodingBackend::Native;
    let grants = match thread.grant.capabilities.len() {
        0 => "None granted".to_owned(),
        count => format!("{count} granted"),
    };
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
        // Whether a section is open is the browser's to keep. Opening or
        // closing all of them at once starts each one again.
        {std::iter::once(expanded()).map(|all| rsx! { div { key: "{all}", class: "a206-sections",
            Section { icon: IconName::Info, title: "Usage and cost", open: true,
                facts::Usage { thread: thread.clone() }
            }
            Section { icon: IconName::File, title: "Context", hint: instructions.clone(),
                facts::ContextWindow { thread: thread.clone() }
                ContextControls { thread: thread.clone() }
            }
            Section { icon: IconName::Lock, title: "Engine and grants", hint: grants.clone(),
                BackendControls { thread: thread.clone() }
            }
            if native {
                Section { icon: IconName::Terminal, title: "Tools",
                    crate::tools::ToolPermissions { thread: id }
                }
                Section { icon: IconName::Clock, title: "Run limits",
                    crate::budgets::RunBudgets { key: "{id}", thread: id }
                }
            }
            Section { icon: IconName::User, title: "Delegation", hint: delegation.clone(),
                Delegation { thread: id, delegates: !thread.subagent_models.is_empty() }
            }
        } })}
    }
}

/// One section of the details. Closed, it holds nothing: what is inside is
/// built when the section first opens, so a closed section reads nothing and
/// asks the gateway for nothing.
#[component]
fn Section(
    icon: IconName,
    title: &'static str,
    /// What is inside, in a few words, shown beside the title.
    #[props(default)]
    hint: Option<String>,
    /// Whether the section starts open.
    #[props(default)]
    open: bool,
    children: Element,
) -> Element {
    let expanded = Details::use_shared().expanded;
    let starts_open = use_hook(|| open || *expanded.peek());
    let mut built = use_signal(|| starts_open);
    rsx! { Disclosure { class: "a206-section", open: starts_open,
        // The browser reports each change, and may report the opening it
        // started with: all that is kept is that the section has been open.
        ontoggle: move |()| if !*built.peek() { built.set(true); },
        summary: rsx! {
            span { class: "a206-section-title", Icon { name: icon, size: IconSize::Sm } "{title}" }
            if let Some(hint) = hint { Text { tag: HtmlTag::Span, class: "a206-section-hint", tone: TextTone::Muted, "{hint}" } }
        },
        if built() { Stack { class: "a206-section-body", {children} } }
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
            h3 { "Subagent models" }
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
    CheckState::from(on)
}

/// The coding-agent backend and the tools it is granted.
#[component]
fn BackendControls(thread: Thread) -> Element {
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
    let availability =
        Availability::enabled_when(!(thread.state == RunState::Running || thread.parent.is_some()));
    let grants = thread.grant.capabilities.clone();
    rsx! { Stack {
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
    rsx! { Checkbox { label: rsx! { "{label}" }, checked: ReadSignal::from(checked), availability: Availability::enabled_when(enabled), onchange: move |allowed| {
        let current = state.data.read().thread(thread).map(|t| (t.backend, t.grant.capabilities.clone()));
        if let Some((backend, capabilities)) = current {
            dispatch(state, Command::SetBackend { thread, backend, capabilities: regranted(capabilities, capability, allowed) });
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
    let availability = Availability::enabled_when(
        native && thread.state != RunState::Running && thread.model.is_some(),
    );
    rsx! { Stack {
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
        h3 { "Project instructions" }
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
