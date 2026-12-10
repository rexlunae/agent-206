//! The Agents page: the agents, then agent profiles, teams and the prompt
//! of each mode, a tab each.
use crate::{PageFrame, State};
use a206_core::{Capability, Mode};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;

#[component]
pub(crate) fn Prompts() -> Element {
    rsx! { PageFrame { icon: IconName::User, title: "Agents", description: "Who does the work: your agents and where they are staffed, profiles a conversation can delegate to, teams of them, and the prompt each mode starts from. Tool permissions are enforced separately at the gateway.",
        // A panel left for another tab stays as it was, so an edit in
        // progress is there on the way back.
        Tabs { label: name!("Agents"), default_value: "agents",
            tabs: rsx! {
                Tab { value: "agents", "Agents" }
                Tab { value: "profiles", "Profiles" }
                Tab { value: "teams", "Teams" }
                Tab { value: "modes", "Mode prompts" }
            },
            TabPanel { value: "agents", keep_mounted: true, crate::agents::AgentsCard {} }
            TabPanel { value: "profiles", keep_mounted: true, crate::profiles::AgentProfilesCard {} }
            TabPanel { value: "teams", keep_mounted: true, crate::teams::AgentTeamsCard {} }
            TabPanel { value: "modes", keep_mounted: true, ModePromptsEditor {} }
        }
    } }
}

/// Editable system prompts for every mode. Reused by both the Agents page and
/// `ModePromptsDialog`.
#[component]
pub(crate) fn ModePromptsEditor() -> Element {
    let prompts = crate::use_snapshot(|snapshot| snapshot.settings.prompts.clone());
    rsx! { Stack {
        for mode in Mode::ALL {
            {
                let entry = prompts.read().iter().find(|p| p.mode == mode).cloned();
                let initial = entry.as_ref().map(|p| p.prompt.clone()).unwrap_or_default();
                let default_caps = entry
                    .as_ref()
                    .map(|p| p.effective_capabilities())
                    .unwrap_or_else(|| mode.default_capabilities());
                let customized = entry
                    .as_ref()
                    .is_some_and(|p| p.default_capabilities.is_some());
                rsx! {
                    PromptEditor {
                        key: "{mode.label()}",
                        mode,
                        initial,
                        default_caps,
                        customized,
                    }
                }
            }
        }
    } }
}

/// Focused modal dialog for editing mode system prompts without leaving the
/// current conversation or page. Stays mounted while closed so `Dialog`
/// restores focus cleanly and never reads snapshot data until opened.
#[component]
pub(crate) fn ModePromptsDialog() -> Element {
    let state = use_context::<State>();
    let overlays = crate::overlays::Overlays::listener();
    let open = overlays.is_some_and(|o| o.mode_prompts());
    let native = use_hook(crate::desktop_windows::active);
    use_effect(move || {
        if !native {
            return;
        }
        if overlays.is_some_and(|o| o.mode_prompts()) {
            crate::desktop_windows::open_mode_prompts();
        } else {
            crate::desktop_windows::close(crate::desktop_windows::WindowKind::ModePrompts);
        }
    });
    if native {
        return rsx! {};
    }
    let error = open.then(|| (state.error)()).flatten();
    rsx! { Dialog {
        open,
        onclose: move |()| {
            if let Some(overlays) = overlays {
                overlays.close_mode_prompts();
            }
        },
        size: DialogSize::Lg,
        scrollable: true,
        title: rsx! { "Mode prompts" },
        description: rsx! { "The system prompt each mode starts from. Tool permissions are enforced separately at the gateway." },
        close_label: name!("Close mode prompts"),
        footer: open.then(|| rsx! {
            Button { variant: ButtonVariant::Primary, onclick: move |_| {
                if let Some(overlays) = overlays {
                    overlays.close_mode_prompts();
                }
            }, "Done" }
        }),
        if open {
            Stack {
                if let Some(report) = error {
                    crate::error::ErrorNotice {
                        report,
                        title: "Could not save prompt".to_string(),
                        dismiss: move |()| {
                            let mut slot = state.error;
                            slot.set(None);
                        },
                    }
                }
                ModePromptsEditor {}
            }
        }
    } }
}

/// One mode's system prompt, closed until it is the one being edited.
#[component]
fn PromptEditor(
    mode: Mode,
    initial: String,
    default_caps: BTreeSet<Capability>,
    customized: bool,
) -> Element {
    let state = use_context::<State>();
    let mut base = use_signal(|| initial.clone());
    let mut prompt = use_signal(|| initial.clone());
    let mut conflict = use_signal(|| None::<String>);
    let mut caps_base = use_signal(|| default_caps.clone());
    let mut caps_draft = use_signal(|| default_caps.clone());
    if initial != *base.peek() {
        let current = prompt.peek().clone();
        if current == *base.peek() {
            prompt.set(initial.clone());
            conflict.set(None);
        } else if current == initial {
            conflict.set(None);
        } else {
            conflict.set(Some(initial.clone()));
        }
        base.set(initial);
    }
    if default_caps != *caps_base.peek() {
        if *caps_draft.peek() == *caps_base.peek() {
            caps_draft.set(default_caps.clone());
        }
        caps_base.set(default_caps);
    }
    let ceiling: Vec<Capability> = mode.ceiling().into_iter().collect();
    let surface = ceiling
        .iter()
        .map(|capability| capability.label())
        .collect::<Vec<_>>()
        .join(", ");
    let current_caps = caps_draft();
    let caps_dirty = current_caps != caps_base();
    rsx! { Disclosure { boxed: true,
        summary: rsx! { Cluster { strong { "{mode.label()}" } if prompt.read().trim().is_empty() { Badge { "No prompt" } } else { Badge { tone: BadgeTone::Success, "Prompt set" } } Badge { tone: BadgeTone::Neutral, "{current_caps.len()} default grants" } if caps_dirty { Badge { tone: BadgeTone::Warning, "Unsaved defaults" } } } },
        Stack {
            Text { tone: TextTone::Muted, "May be granted at most: {surface}." }
            Stack { gap: StackGap::S1,
                Cluster { justify: ClusterJustify::Between,
                    Text { tag: HtmlTag::Span, tone: TextTone::Muted, "Default capabilities for new {mode.label()} conversations" }
                    Cluster {
                        if caps_dirty {
                            Button {
                                size: ButtonSize::Sm,
                                variant: ButtonVariant::Secondary,
                                onclick: move |_| {
                                    let next = caps_draft();
                                    state.save_settings(|settings| {
                                        if let Some(entry) = settings.prompts.iter_mut().find(|p| p.mode == mode) {
                                            entry.default_capabilities = Some(next.clone());
                                        }
                                    });
                                },
                                "Save defaults"
                            }
                        }
                        if customized {
                            Button {
                                size: ButtonSize::Sm,
                                variant: ButtonVariant::Ghost,
                                onclick: move |_| {
                                    caps_draft.set(mode.default_capabilities());
                                    state.save_settings(|settings| {
                                        if let Some(entry) = settings.prompts.iter_mut().find(|p| p.mode == mode) {
                                            entry.default_capabilities = None;
                                        }
                                    });
                                },
                                "Reset defaults"
                            }
                        }
                    }
                }
                Cluster {
                    for cap in ceiling {
                        {
                            let is_on = current_caps.contains(&cap);
                            let checked = ReadSignal::new(Signal::new(CheckState::from(is_on)));
                            rsx! {
                                Checkbox {
                                    key: "{cap:?}",
                                    label: rsx! { "{cap.label()}" },
                                    checked,
                                    onchange: move |allowed: bool| {
                                        let mut next = caps_draft.peek().clone();
                                        cap.toggle_in(&mut next, allowed);
                                        caps_draft.set(next);
                                    },
                                }
                            }
                        }
                    }
                }
            }
            if conflict().is_some() {
                Alert { tone: AlertTone::Warning, title: rsx! { "Prompt changed elsewhere" },
                    p { "Another view saved a different prompt for {mode.label()}. Save to keep your edits, or load the saved prompt." }
                    Cluster { Button { id: "load-saved-{mode.label()}", size: ButtonSize::Sm, variant: ButtonVariant::Secondary,
                        onclick: move |_| {
                            prompt.set(base());
                            conflict.set(None);
                        },
                        "Load saved prompt"
                    } }
                }
            }
            Field { label: rsx! { "System prompt" }, Textarea { value: ReadSignal::from(prompt), oninput: move |v: String| {
                if v == *base.peek() && conflict.peek().is_some() {
                    conflict.set(None);
                }
                prompt.set(v);
            }, rows: "6" } }
            Cluster { Button { variant: ButtonVariant::Secondary, onclick: move |_| {
                conflict.set(None);
                let next_caps = if caps_dirty { Some(caps_draft()) } else { None };
                state.save_settings(|settings| {
                    if let Some(entry) = settings.prompts.iter_mut().find(|p| p.mode == mode) {
                        entry.prompt = prompt();
                        if let Some(ref caps) = next_caps {
                            entry.default_capabilities = Some(caps.clone());
                        }
                    }
                });
            }, if conflict().is_some() { "Overwrite saved prompt" } else { "Save prompt" } } }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlays::{DialogBusy, Open, Overlays};
    use crate::route::tests::Live;

    #[test]
    fn mode_prompts_dialog_stays_mounted_when_closed_and_edits_when_open() {
        #[component]
        fn Host() -> Element {
            let busy = DialogBusy::new();
            let overlays = use_context_provider(|| {
                Overlays::new(
                    Open {
                        appearance: Signal::new(false),
                        settings: Signal::new(None),
                        pending: Signal::new(None),
                        busy,
                    },
                    Signal::new(false),
                    busy,
                    Signal::new(false),
                    crate::tasks::Tasks::new(),
                    crate::conversation::Details {
                        open: Signal::new(None),
                        expanded: Signal::new(false),
                    },
                )
            });
            rsx! {
                Button { id: "open-mode-prompts", onclick: move |_| overlays.open_mode_prompts(), "Open mode prompts" }
                ModePromptsDialog {}
            }
        }
        let mut page = Live::page(crate::empty_snapshot(), || rsx! { Host {} });
        let closed = page.html();
        assert!(
            closed.contains("Mode prompts</h2>"),
            "dialog stays mounted while closed: {closed}"
        );
        assert!(
            !closed.contains("Save prompt"),
            "closed dialog must not mount mode prompt editors: {closed}"
        );
        page.click_id("open-mode-prompts");
        let opened = page.html();
        for mode in Mode::ALL {
            assert!(
                opened.contains(mode.label()),
                "missing mode {}: {opened}",
                mode.label()
            );
        }
        assert_eq!(
            opened.matches("Save prompt").count(),
            Mode::ALL.len(),
            "{opened}"
        );
        page.click_named("Close mode prompts");
        let after_close = page.html();
        assert!(
            after_close.contains("Mode prompts</h2>"),
            "dialog stays mounted after close: {after_close}"
        );
        assert!(
            !after_close.contains("Save prompt"),
            "dialog body unmounts after close: {after_close}"
        );
    }

    /// A prompt being edited is still there after a look at another tab.
    #[test]
    fn a_tab_left_for_another_keeps_its_edit() {
        let snapshot = crate::empty_snapshot();
        assert!(
            snapshot
                .settings
                .prompts
                .iter()
                .all(|entry| !entry.prompt.trim().is_empty()),
            "every mode starts with a prompt"
        );
        let mut page = Live::page(snapshot, || rsx! { Prompts {} });
        page.click_id("modes");
        assert!(!page.html().contains("No prompt"));
        // Emptied, a prompt's badge says so; nothing is saved.
        page.type_into_first("fc-input", "");
        assert_eq!(page.html().matches("No prompt").count(), 1);
        page.click_id("profiles");
        page.click_id("modes");
        assert_eq!(
            page.html().matches("No prompt").count(),
            1,
            "the edit was lost with its tab"
        );
    }

    #[test]
    fn prompt_editor_syncs_pristine_and_flags_dirty_conflict() {
        #[component]
        fn SyncHost() -> Element {
            let mut state = use_context::<State>();
            rsx! {
                Button { id: "external-empty", onclick: move |_| {
                    state.data.write().settings.prompts[0].prompt.clear();
                }, "External clear" }
                Button { id: "external-other", onclick: move |_| {
                    state.data.write().settings.prompts[0].prompt = "Saved elsewhere".to_owned();
                }, "External save" }
                ModePromptsEditor {}
            }
        }
        let mut page = Live::page(crate::empty_snapshot(), || rsx! { SyncHost {} });
        // Pristine editor follows an external clear immediately.
        assert_eq!(page.html().matches("No prompt").count(), 0);
        page.click_id("external-empty");
        assert_eq!(
            page.html().matches("No prompt").count(),
            1,
            "pristine editor must reflect external change"
        );
        // Dirty local edit is preserved when another view saves a conflicting prompt.
        page.type_into_first("fc-input", "My unsaved local draft");
        assert_eq!(page.html().matches("No prompt").count(), 0);
        page.click_id("external-other");
        let conflicted = page.html();
        assert!(
            conflicted.contains("Prompt changed elsewhere"),
            "dirty draft conflict must be surfaced: {conflicted}"
        );
        // Loading the saved prompt resolves the conflict.
        page.click_id("load-saved-Chat");
        assert!(!page.html().contains("Prompt changed elsewhere"));
    }
}
