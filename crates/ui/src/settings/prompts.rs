//! The Agents page: the agents, then agent profiles, teams and the prompt
//! of each mode, a tab each.
use crate::{PageFrame, State};
use a206_core::Mode;
use fc_dioxus::prelude::*;

#[component]
pub(crate) fn Prompts() -> Element {
    let prompts = crate::use_snapshot(|snapshot| snapshot.settings.prompts.clone());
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
            TabPanel { value: "modes", keep_mounted: true,
                Stack {
                    for mode in Mode::ALL {
                        PromptEditor { key: "{mode.label()}", mode,
                            initial: prompts.read().iter().find(|p| p.mode == mode).map(|p| p.prompt.clone()).unwrap_or_default() }
                    }
                }
            }
        }
    } }
}

/// One mode's system prompt, closed until it is the one being edited.
#[component]
fn PromptEditor(mode: Mode, initial: String) -> Element {
    let state = use_context::<State>();
    let mut prompt = use_signal(|| initial);
    let surface = mode
        .ceiling()
        .iter()
        .map(|capability| capability.label())
        .collect::<Vec<_>>()
        .join(", ");
    rsx! { Disclosure { boxed: true,
        summary: rsx! { Cluster { strong { "{mode.label()}" } if prompt.read().trim().is_empty() { Badge { "No prompt" } } else { Badge { tone: BadgeTone::Success, "Prompt set" } } } },
        Stack {
            Text { tone: TextTone::Muted, "May be granted at most: {surface}." }
            Field { label: rsx! { "System prompt" }, Textarea { value: ReadSignal::from(prompt), oninput: move |v| prompt.set(v), rows: "6" } }
            Cluster { Button { variant: ButtonVariant::Secondary, onclick: move |_| { state.save_settings(|settings| { if let Some(entry) = settings.prompts.iter_mut().find(|p| p.mode == mode) { entry.prompt = prompt(); } }); }, "Save prompt" } }
        }
    } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::tests::Live;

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
}
