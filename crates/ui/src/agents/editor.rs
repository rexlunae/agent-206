//! Creating or editing an agent: a dialog of steps, Who it is, What it
//! does, Who it works with and How it works, saved against the version the
//! user opened (AGT-005).
use crate::{agent_files::Toggle, error::ErrorNotice};
use a206_core::{
    Agent, AgentDraft, AgentModel, Capability, Command, ErrorReport, Function, Snapshot,
    agents::{
        MAX_ACTIVE, MAX_AVATAR, MAX_INSTRUCTIONS, MAX_NAME, MAX_PERSONALITY, MAX_REVIEWERS,
        MAX_ROLE, MAX_ROUTES, grantable_everywhere, narrow,
    },
    profiles::{id_for, valid_id},
};
use fc_dioxus::prelude::*;

/// The model choice's value for a model it names that no catalog lists.
const KEPT: &str = "kept";

/// A step of the dialog.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Who,
    Work,
    Team,
    How,
}
impl Part {
    const ALL: [Self; 4] = [Self::Who, Self::Work, Self::Team, Self::How];
    fn title(self) -> &'static str {
        match self {
            Self::Who => "Who it is",
            Self::Work => "What it does",
            Self::Team => "Who it works with",
            Self::How => "How it works",
        }
    }
    fn next(self) -> Option<Self> {
        Self::ALL
            .iter()
            .position(|part| *part == self)
            .and_then(|at| Self::ALL.get(at + 1))
            .copied()
    }
    fn previous(self) -> Option<Self> {
        Self::ALL
            .iter()
            .position(|part| *part == self)
            .and_then(|at| at.checked_sub(1))
            .and_then(|at| Self::ALL.get(at))
            .copied()
    }
}

/// What the form holds, checked against the gateway's limits.
/// The step the editor opens on, when a caller provides one; else Who.
#[derive(Clone, Copy)]
struct OpensAt(Part);

#[derive(Clone, PartialEq)]
struct Fields {
    id: String,
    name: String,
    avatar: String,
    role: String,
    personality: String,
    instructions: String,
    /// How many agents it hands tickets to, and how many review its tickets.
    routes: usize,
    reviewers: usize,
}
impl Fields {
    /// Why the step `part` cannot be saved yet, if it cannot.
    fn problem(&self, part: Part) -> Option<&'static str> {
        match part {
            Part::Who if !valid_id(self.id.trim()) => {
                Some("The ID is 1–64 lowercase letters, digits, - or _.")
            }
            Part::Who if self.name.trim().is_empty() || self.name.trim().len() > MAX_NAME => {
                Some("The name is 1–80 bytes.")
            }
            Part::Who if self.avatar.trim().len() > MAX_AVATAR => {
                Some("The avatar is at most 16 bytes: an emoji or a short glyph.")
            }
            Part::Who if self.role.trim().is_empty() || self.role.trim().len() > MAX_ROLE => {
                Some("The role says what the agent is responsible for, in up to 2 KiB.")
            }
            Part::Who if self.personality.trim().len() > MAX_PERSONALITY => {
                Some("The personality is at most 8 KiB.")
            }
            Part::Team if self.routes > MAX_ROUTES => {
                Some("It hands tickets to at most 32 agents.")
            }
            Part::Team if self.reviewers > MAX_REVIEWERS => {
                Some("At most 8 agents review its tickets.")
            }
            Part::How if self.instructions.len() > MAX_INSTRUCTIONS => {
                Some("The instructions are at most 16 KiB.")
            }
            _ => None,
        }
    }
    fn complete(&self) -> bool {
        Part::ALL.iter().all(|part| self.problem(*part).is_none())
    }
}

/// The models the provider APIs list, as choices: the value is the
/// choice's position, the label names the model and its connection.
fn model_choices(snapshot: &Snapshot) -> Vec<(AgentModel, String)> {
    AgentModel::listed(snapshot)
        .map(|(choice, model, provider)| {
            let connection = crate::shared_providers::named(provider, provider.label.clone());
            (choice, format!("{} on {connection}", model.name))
        })
        .collect()
}

/// The model choices as a select offers them, by position. Two connections
/// with the same label offering the same model cannot be told apart when the
/// agent starts, so such a choice is shown but cannot be picked.
fn model_options(models: &[(AgentModel, String)]) -> Vec<SelectChoice> {
    let mut shared = std::collections::BTreeMap::<&AgentModel, usize>::new();
    for (choice, _) in models {
        *shared.entry(choice).or_default() += 1;
    }
    models
        .iter()
        .enumerate()
        .map(|(at, (choice, label))| {
            let mut option = SelectChoice::new(at.to_string(), label.clone());
            if shared.get(choice).is_some_and(|count| *count > 1) {
                option.disabled = true;
                option.description = Some(
                    "Two connections share this label. Give them different labels in Providers to choose it."
                        .to_owned(),
                );
            }
            option
        })
        .collect()
}

/// The dialog. `initial` is the agent being edited, or `None` for a new
/// one; `onsaved` gets the saved agent's ID.
#[component]
pub(crate) fn AgentDialog(
    initial: Option<Agent>,
    onclose: EventHandler<()>,
    onsaved: EventHandler<String>,
) -> Element {
    let creating = initial.is_none();
    let start = initial
        .as_ref()
        .map(|agent| agent.definition.clone())
        .unwrap_or_else(AgentDraft::blank);
    // The digest of the version the form opened on, kept with that draft: a
    // newer version read meanwhile must make the save a conflict.
    let digest = use_hook(|| initial.as_ref().map(|agent| agent.digest.clone()));
    let kept = use_hook(|| start.clone());
    let mut id = use_signal(|| start.id.clone());
    let mut id_edited = use_signal(|| !creating);
    let mut name = use_signal(|| start.name.clone());
    let mut avatar = use_signal(|| start.avatar.clone().unwrap_or_default());
    let mut role = use_signal(|| start.role.clone());
    let mut personality = use_signal(|| start.personality.clone().unwrap_or_default());
    let mut instructions = use_signal(|| start.instructions.clone());
    let mut function = use_signal(|| start.function);
    let state = use_context::<crate::State>();
    let models = crate::use_snapshot(model_choices);
    let initial_model = if creating {
        AgentModel::suggested(&state.data.peek())
    } else {
        start.model.clone()
    };
    let mut model = use_signal(|| initial_model);
    let mut effort = use_signal(|| start.effort.clone());
    let efforts = crate::use_snapshot(move |snapshot| match model.read().as_ref() {
        Some(model) => model.efforts(snapshot),
        None => Vec::new(),
    });
    let mut own = use_signal(|| start.capabilities.clone());
    let mut everywhere = use_signal(|| start.everywhere.clone());
    let mut routes = use_signal(|| start.routes.clone());
    let mut reviewers = use_signal(|| start.reviewers.clone());
    let mut max_active = use_signal(|| start.max_active);
    let opens_at = try_use_context::<OpensAt>().map_or(Part::Who, |OpensAt(part)| part);
    let mut at = use_signal(|| opens_at);
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let others = super::use_agents();

    let fields = Fields {
        id: id(),
        name: name(),
        avatar: avatar(),
        role: role(),
        personality: personality(),
        instructions: instructions(),
        routes: routes.read().len(),
        reviewers: reviewers.read().len(),
    };
    let shown = at();
    let problem = fields.problem(shown);
    let complete = fields.complete();
    let draft = move || AgentDraft {
        id: id.peek().trim().to_owned(),
        name: name.peek().trim().to_owned(),
        role: role.peek().trim().to_owned(),
        personality: crate::agent_files::optional(&personality.peek()),
        function: *function.peek(),
        instructions: instructions.peek().clone(),
        model: model.peek().clone(),
        helper_models: kept.helper_models.clone(),
        capabilities: own.peek().clone(),
        // Only what its function and own set still allow is sent.
        everywhere: everywhere
            .peek()
            .intersection(&grantable_everywhere(*function.peek(), own.peek().as_ref()))
            .copied()
            .collect(),
        tool_permissions: kept.tool_permissions.clone(),
        routes: routes.peek().clone(),
        reviewers: reviewers.peek().clone(),
        skills: kept.skills.clone(),
        max_active: *max_active.peek(),
        // An effort is for the model; without one it is for nothing.
        effort: model.peek().as_ref().and(effort.peek().clone()),
        accepts_from: kept.accepts_from.clone(),
        avatar: crate::agent_files::optional(&avatar.peek()),
        disabled: kept.disabled,
    };
    let save = move |_| {
        let draft = draft();
        let saved = draft.id.clone();
        let expected_digest = digest.clone();
        busy.set(true);
        failure.set(None);
        crate::send_from(
            state,
            Command::SaveAgent {
                draft,
                expected_digest,
            },
            busy,
            failure,
            None,
            move |taken| {
                if taken {
                    onsaved.call(saved)
                }
            },
        );
    };

    let function_value = use_memo(move || Some(format!("{:?}", function())));
    let model_value = use_memo(move || {
        let chosen = model();
        Some(
            models
                .read()
                .iter()
                .position(|(choice, _)| Some(choice) == chosen.as_ref())
                .map_or_else(
                    || if chosen.is_some() { KEPT } else { "none" }.to_owned(),
                    |at| at.to_string(),
                ),
        )
    });
    let active_value = use_memo(move || Some(max_active().to_string()));
    let effort_value = use_memo(move || Some(effort().unwrap_or_default()));
    // A model it names that no catalog lists now stays a choice of its own,
    // so the form never shows a chosen model as not chosen.
    let unlisted = model()
        .filter(|chosen| models.read().iter().all(|(choice, _)| choice != chosen))
        .map(|chosen| format!("{chosen} (not listed now)"));
    let ceiling = function().ceiling();
    // What may be granted on the agent: beyond any project, within its
    // function and its own set. Starting helpers needs no grant: it is on
    // unless its own set leaves it out (RUN-058).
    let beyond = grantable_everywhere(function(), own().as_ref());
    let helpers = own()
        .as_ref()
        .is_none_or(|own| own.contains(&Capability::SpawnAgent));
    let teammates: Vec<MultiOption> = others
        .value
        .read()
        .iter()
        .flat_map(|listed| listed.agents.iter())
        .filter(|agent| agent.id != id())
        .map(|agent| MultiOption {
            value: agent.id.clone(),
            title: agent.name.clone(),
            description: Some(agent.function.label().to_owned()),
            availability: Availability::Enabled,
        })
        .collect();
    // An agent a field names that the gateway no longer lists stays a
    // choice in that field only, so it can be taken off there and is not
    // offered anywhere new.
    let listed = others.value.read().is_some();
    let route_options = with_missing(&teammates, &routes(), listed);
    let reviewer_options = with_missing(&teammates, &reviewers(), listed);

    rsx! { Dialog { open: true, onclose: move |_| if !busy() { onclose.call(()) }, size: DialogSize::Xl, scrollable: true,
        title: rsx! { if creating { "New agent" } else { "Edit {kept.name}" } },
        footer: rsx! {
            Button { variant: ButtonVariant::Ghost, availability: Availability::enabled_when(!busy()), onclick: move |_| onclose.call(()), "Cancel" }
            if let Some(previous) = shown.previous() {
                Button { variant: ButtonVariant::Secondary, onclick: move |_| at.set(previous), "Back" }
            }
            if let Some(next) = shown.next() {
                Button { variant: if creating && !complete { ButtonVariant::Primary } else { ButtonVariant::Secondary },
                    availability: Availability::enabled_when(problem.is_none()),
                    onclick: move |_| at.set(next), "Next" }
            }
            if !creating || shown.next().is_none() || complete {
                Button { variant: ButtonVariant::Primary, availability: Availability::enabled_when(complete && !busy()), onclick: save,
                    if busy() { "Saving…" } else if creating { "Create agent" } else { "Save agent" } }
            }
        },
        Stack {
            Steps { label: name!("Agent steps"),
                for part in Part::ALL {
                    PartStep { key: "{part:?}", part, current: part == shown,
                        state: if part == shown { StepState::Upcoming } else if fields.problem(part).is_none() { StepState::Complete } else { StepState::Failed },
                        onchoose: move |part| at.set(part) }
                }
            }
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Agent not saved".to_string(), dismiss: move |()| failure.set(None) }
            }
            match shown {
                Part::Who => rsx! {
                    Field { label: rsx! { "Name" }, Input { value: ReadSignal::from(name), oninput: move |value: String| {
                        if creating && !*id_edited.peek() {
                            id.set(id_for(&value));
                        }
                        name.set(value);
                    }, placeholder: "What you call it" } }
                    if creating {
                        Field { label: rsx! { "ID" }, hint: rsx! { "Auto-filled from name. Lowercase letters, digits, - and _. Cannot be changed later." },
                            Input { value: ReadSignal::from(id), oninput: move |value| {
                                id_edited.set(true);
                                id.set(value);
                            }, placeholder: "release-manager" }
                        }
                    } else {
                        Field { label: rsx! { "ID" }, code { "{kept.id}" } }
                    }
                    Field { label: rsx! { "Avatar" }, hint: rsx! { "An emoji or a short glyph shown beside its name. Leave empty for its initials." },
                        Input { value: ReadSignal::from(avatar), oninput: move |value| avatar.set(value) }
                    }
                    Field { label: rsx! { "Role" }, hint: rsx! { "What it is responsible for, and what it is not." },
                        Textarea { value: ReadSignal::from(role), oninput: move |value| role.set(value), rows: "3" }
                    }
                    Field { label: rsx! { "Personality" }, hint: rsx! { "Optional: its voice, temperament and habits of mind." },
                        Textarea { value: ReadSignal::from(personality), oninput: move |value| personality.set(value), rows: "3" }
                    }
                },
                Part::Work => rsx! {
                    Field { label: rsx! { "Function" }, hint: rsx! { {function().purpose()} },
                        Select { label: name!("Agent function"), value: ReadSignal::from(function_value),
                            options: Function::ALL.into_iter().map(|f| SelectChoice::new(format!("{f:?}"), f.label())).collect(),
                            onchange: move |value: String| {
                                if let Some(chosen) = Function::ALL.into_iter().find(|f| format!("{f:?}") == value) {
                                    function.set(chosen);
                                    // Its own capabilities stay within the new ceiling.
                                    let ceiling = chosen.ceiling();
                                    own.with_mut(|own| if let Some(set) = own { set.retain(|c| ceiling.contains(c)); });
                                }
                            } }
                    }
                    Field { label: rsx! { "Model" }, hint: rsx! { "Chosen from the models your providers list. Until you choose one, it cannot start work." },
                        Select { label: name!("Agent model"), value: ReadSignal::from(model_value),
                            options: std::iter::once(SelectChoice::new("none", "Not chosen yet"))
                                .chain(unlisted.map(|label| SelectChoice::new(KEPT, label)))
                                .chain(model_options(&models.read()))
                                .collect(),
                            onchange: move |value: String| if value != KEPT {
                                let chosen = value.parse::<usize>().ok().and_then(|at| models.peek().get(at).map(|(choice, _)| choice.clone()));
                                // An effort the new model does not offer goes.
                                let offered = chosen.as_ref().map(|model: &AgentModel| model.efforts(&state.data.peek())).unwrap_or_default();
                                if effort.peek().as_ref().is_some_and(|e| !offered.contains(e)) {
                                    effort.set(None);
                                }
                                model.set(chosen)
                            } }
                    }
                    if !efforts.read().is_empty() || effort.read().is_some() {
                        Field { label: rsx! { "Reasoning effort" }, hint: rsx! { "Its conversations start at this effort on its model. A conversation can still change it." },
                            Select { label: name!("Agent reasoning effort"), value: ReadSignal::from(effort_value),
                                options: std::iter::once(SelectChoice::new("", "Provider's default"))
                                    .chain(effort().filter(|e| !efforts.read().contains(e)).map(|e| SelectChoice::new(e.clone(), format!("{e} (not offered now)"))))
                                    .chain(efforts.read().iter().map(|e| SelectChoice::new(e.clone(), if e == "none" { "No reasoning".to_owned() } else { e.clone() })))
                                    .collect(),
                                onchange: move |value: String| effort.set((!value.is_empty()).then_some(value)) }
                        }
                    }
                    Field { label: rsx! { "The most it may hold" }, hint: rsx! { "Its function allows these. Narrow them here; each project's staffing grants within what is left." },
                      Stack {
                        Toggle { label: rsx! { "Everything its function allows" }, selected: own().is_none(),
                            onchange: move |all: bool| own.set(if all { None } else { Some(function.peek().ceiling()) }) }
                        if let Some(set) = own() {
                            for capability in ceiling.iter().copied() {
                                Toggle { key: "{capability:?}", label: rsx! { "{capability.label()}" }, selected: set.contains(&capability),
                                    onchange: move |on: bool| own.with_mut(|own| narrow(own, capability, on)) }
                            }
                        }
                      }
                    }
                    Field { label: rsx! { "What it may do on every project" }, hint: rsx! { "These act beyond any one project, so they are granted here, once. Each project's staffing grants what acts on that project. Starting subagents is on for every agent; a subagent never holds more than the agent that starts it." },
                      Stack {
                        Toggle { label: rsx! { "{Capability::SpawnAgent.label()}" }, selected: helpers,
                            onchange: move |on: bool| own.with_mut(|own| {
                                if own.is_none() && !on { *own = Some(function.peek().ceiling()); }
                                narrow(own, Capability::SpawnAgent, on);
                            }) }
                        for capability in beyond {
                            Toggle { key: "everywhere-{capability:?}", label: rsx! { "{capability.label()}" }, selected: everywhere.read().contains(&capability),
                                onchange: move |on: bool| everywhere.with_mut(|set| capability.toggle_in(set, on)) }
                        }
                      }
                    }
                },
                Part::Team => rsx! {
                    if let Some(report) = (others.failure)() {
                        ErrorNotice { report, title: "Other agents unavailable".to_string() }
                        Cluster { Button { variant: ButtonVariant::Secondary, onclick: move |_| others.reload(), "Try again" } }
                    }
                    Field { label: rsx! { "Hands tickets to" }, hint: rsx! { "The agents it may pass work on to. It hands tickets to no one else." },
                        MultiSelect { label: rsx! { "Agents it hands tickets to" }, legend: rsx! { "Hands tickets to" }, name: "routes",
                            options: route_options, values: ReadSignal::from(routes), onchange: move |chosen| routes.set(chosen) }
                    }
                    Field { label: rsx! { "Reviewed by" }, hint: rsx! { "Agents that review its tickets before they close." },
                        MultiSelect { label: rsx! { "Agents that review its tickets" }, legend: rsx! { "Reviewed by" }, name: "reviewers",
                            options: reviewer_options, values: ReadSignal::from(reviewers), onchange: move |chosen| reviewers.set(chosen) }
                    }
                    Field { label: rsx! { "Tickets at once" }, hint: rsx! { "How many tickets it works at the same time." },
                        Select { label: name!("Tickets it works at once"), value: ReadSignal::from(active_value),
                            options: (1..=MAX_ACTIVE).map(|n| SelectChoice::new(n.to_string(), n.to_string())).collect(),
                            onchange: move |value: String| if let Ok(n) = value.parse() { max_active.set(n) } }
                    }
                },
                Part::How => rsx! {
                    Field { label: rsx! { "Instructions" }, hint: rsx! { "Standing working instructions. They describe how to work; they cannot grant permissions." },
                        Textarea { value: ReadSignal::from(instructions), oninput: move |value| instructions.set(value), rows: "10" }
                    }
                },
            }
            if let Some(problem) = problem { Text { tone: TextTone::Muted, "{problem}" } }
        }
    } }
}

#[component]
fn PartStep(part: Part, current: bool, state: StepState, onchoose: EventHandler<Part>) -> Element {
    let choose = use_callback(move |()| onchoose.call(part));
    rsx! { Step { state, current, action: StepAction::Button(choose), "{part.title()}" } }
}

/// `teammates`, and each of `chosen` the gateway no longer lists, marked
/// so, once the listing has been read.
fn with_missing(teammates: &[MultiOption], chosen: &[String], listed: bool) -> Vec<MultiOption> {
    let mut options = teammates.to_vec();
    if listed {
        for missing in chosen {
            if options.iter().all(|option| option.value != *missing) {
                options.push(MultiOption {
                    title: missing.clone(),
                    description: Some("Not listed now".to_owned()),
                    value: missing.clone(),
                    availability: Availability::Enabled,
                });
            }
        }
    }
    options
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_model_two_connections_share_cannot_be_chosen() {
        let model = |connection: &str| super::AgentModel {
            model: "m".into(),
            connection: Some(connection.into()),
        };
        let options = super::model_options(&[
            (model("work"), "M on work".into()),
            (model("work"), "M on work".into()),
            (model("home"), "M on home".into()),
        ]);
        assert!(options[0].disabled && options[1].disabled);
        assert!(!options[2].disabled);
    }

    #[test]
    fn a_missing_agent_stays_only_where_it_is_chosen() {
        let listed = vec![super::MultiOption {
            value: "rae".into(),
            title: "Rae".into(),
            description: None,
            availability: super::Availability::Enabled,
        }];
        let routes = super::with_missing(&listed, &["sam".to_owned()], true);
        let reviewers = super::with_missing(&listed, &[], true);
        assert!(routes.iter().any(|option| option.value == "sam"));
        assert!(reviewers.iter().all(|option| option.value != "sam"));
        // Before the listing is read, nothing is marked missing.
        assert_eq!(
            super::with_missing(&listed, &["sam".to_owned()], false).len(),
            1
        );
    }
    use super::*;

    fn fields() -> Fields {
        Fields {
            id: "release-manager".into(),
            name: "Rae".into(),
            avatar: String::new(),
            role: "Ships releases.".into(),
            personality: String::new(),
            instructions: String::new(),
            routes: 2,
            reviewers: 1,
        }
    }

    #[test]
    fn each_step_says_what_it_still_needs() {
        assert!(fields().complete());
        let bad_id = Fields {
            id: "Release Manager".into(),
            ..fields()
        };
        assert!(bad_id.problem(Part::Who).is_some());
        assert!(bad_id.problem(Part::How).is_none());
        let no_role = Fields {
            role: "  ".into(),
            ..fields()
        };
        assert!(!no_role.complete());
        let long = Fields {
            instructions: "x".repeat(MAX_INSTRUCTIONS + 1),
            ..fields()
        };
        assert!(long.problem(Part::How).is_some());
        assert!(long.problem(Part::Who).is_none());
        let crowded = Fields {
            reviewers: MAX_REVIEWERS + 1,
            ..fields()
        };
        assert!(crowded.problem(Part::Team).is_some());
        let routed = Fields {
            routes: MAX_ROUTES + 1,
            ..fields()
        };
        assert!(!routed.complete());
    }

    #[test]
    fn steps_go_forward_and_back_in_order() {
        assert_eq!(Part::Who.next(), Some(Part::Work));
        assert_eq!(Part::How.next(), None);
        assert_eq!(Part::Who.previous(), None);
        assert_eq!(Part::How.previous(), Some(Part::Team));
    }
}

/// Typing into the editor's fields at desktop timing (see
/// `conversation::typing_tests`): a field given its text back on a render
/// would lose keys and its caret. Each draft-holding field gets a case.
#[cfg(test)]
mod typing_tests {
    use super::{AgentDialog, OpensAt, Part};
    use a206_core::{Agent, Snapshot};
    use fc_dioxus::prelude::*;
    use fc_dioxus::testing::LateHost;

    #[derive(Clone, Debug, PartialEq, Routable)]
    enum EditorRoute {
        #[route("/")]
        EditorView {},
    }

    #[component]
    fn EditorView() -> Element {
        let data = use_context::<Signal<Snapshot>>();
        let mut state = crate::route::tests::loaded_state(data.peek().clone());
        state.data = data;
        use_context_provider(|| state);
        rsx! { AgentDialog {
        initial: Some(rae()),
        onclose: move |()| {}, onsaved: move |_: String| {} } }
    }

    fn editor_app() -> Element {
        rsx! { Router::<EditorRoute> {} }
    }

    /// The agent being edited, with every text field filled in.
    fn rae() -> Agent {
        let mut rae = crate::agents::tests::agent("rae", "Rae Lindqvist");
        rae.definition.avatar = Some("🦊RL".into());
        rae.definition.personality = Some("Calm and exact.".into());
        rae
    }

    /// The editor open on `part`, focused on the field showing `text`, with
    /// the caret after `caret` characters; and the snapshot it reads.
    fn editor(part: Part, text: &str, caret: usize) -> (LateHost, Signal<Snapshot>) {
        let dom = VirtualDom::new(editor_app);
        let data = dom.in_scope(ScopeId::ROOT, || Signal::new(crate::empty_snapshot()));
        dom.provide_root_context(data);
        dom.provide_root_context(OpensAt(part));
        dom.provide_root_context(std::rc::Rc::new(dioxus::history::MemoryHistory::default())
            as std::rc::Rc<dyn dioxus::history::History>);
        let mut host = LateHost::from_dom(dom);
        host.settle();
        let index = host
            .fields()
            .position(|field| field.text() == text)
            .unwrap_or_else(|| panic!("a field shows {text:?}"));
        assert!(host.focus(index));
        host.set_caret(caret);
        (host, data)
    }

    /// Types `typed` fast after `caret` characters of `text`, with the
    /// gateway's snapshot changing between keys, and checks every key and
    /// the caret are kept and nothing was written back into the field.
    fn types_into(part: Part, text: &str, caret: usize, typed: &str) {
        let (mut host, mut data) = editor(part, text, caret);
        for (index, key) in typed.chars().enumerate() {
            host.type_text(&key.to_string());
            host.dom()
                .in_scope(ScopeId::ROOT, || data.write().last_event = index as u64 + 1);
        }
        host.settle();
        let field = host.field().expect("the field is still focused");
        let at = text
            .char_indices()
            .nth(caret)
            .map_or(text.len(), |(at, _)| at);
        let expected = format!("{}{typed}{}", &text[..at], &text[at..]);
        assert_eq!(
            (field.text().to_owned(), field.caret(), field.writes()),
            (expected, caret + typed.chars().count(), 0)
        );
    }

    #[test]
    fn fast_typing_in_the_middle_of_the_name_keeps_every_key_and_the_caret() {
        types_into(Part::Who, "Rae Lindqvist", 3, "-Ann");
    }

    #[test]
    fn fast_typing_in_the_middle_of_the_avatar_keeps_every_key_and_the_caret() {
        types_into(Part::Who, "🦊RL", 2, "ab");
    }

    #[test]
    fn fast_typing_in_the_middle_of_the_role_keeps_every_key_and_the_caret() {
        let role = rae().definition.role;
        types_into(Part::Who, &role, 4, "also ");
    }

    #[test]
    fn fast_typing_in_the_middle_of_the_personality_keeps_every_key_and_the_caret() {
        types_into(Part::Who, "Calm and exact.", 5, "but warm ");
    }

    #[test]
    fn fast_typing_in_the_middle_of_the_instructions_keeps_every_key_and_the_caret() {
        let instructions = rae().definition.instructions;
        types_into(Part::How, &instructions, 4, "all ");
    }
}
