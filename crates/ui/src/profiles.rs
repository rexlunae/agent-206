//! The user's agent profiles: listed on the Modes page, and offered when
//! creating a delegated conversation. Profiles are files in the gateway's
//! profile, so both read a fresh listing rather than the snapshot.
use crate::{
    State,
    agent_files::{
        Editing, EditorActions, IdentityFields, Problems, SaveFailure, Toggle, identity_valid,
        load_profiles, optional, save,
    },
    dispatch,
    error::ErrorNotice,
};
use a206_core::{AgentProfile, AgentProfileDraft, AgentProfiles, Command, ErrorReport, Mode};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;

fn selected<'a>(
    listed: &'a AgentProfiles,
    chosen: Option<&str>,
) -> Result<Option<&'a AgentProfile>, ErrorReport> {
    match chosen {
        None => Ok(None),
        Some(id) => listed.get(id).map(Some).ok_or_else(|| ErrorReport::new(
            a206_core::ErrorKind::NotFound, format!("Selected profile {id} is unavailable. Choose another profile or explicitly choose No profile."))),
    }
}

fn profile_mode(value: &str) -> Option<Mode> {
    Mode::ALL
        .into_iter()
        .find(|candidate| candidate.label() == value)
}

pub(crate) use a206_core::profiles::delegation;

/// The profiles on the Modes page, with any file that could not be used.
#[component]
pub(crate) fn AgentProfilesCard() -> Element {
    let mut profiles = use_signal(AgentProfiles::default);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut editing = use_signal(|| None::<Editing<AgentProfile>>);
    let reload = move || {
        spawn(async move {
            match load_profiles().await {
                Ok(list) => {
                    failure.set(None);
                    profiles.set(list);
                }
                Err(report) => failure.set(Some(report)),
            }
        });
    };
    use_hook(reload);
    let listed = profiles();
    rsx! { Card { variant: CardVariant::Elevated,
        CardHeader { CardTitle { "Agent profiles" } CardSubtitle { "Presets a delegated conversation can start from. A profile only narrows what the delegating conversation could give." } }
        CardBody {
            if let Some(report) = failure() { ErrorNotice { report, title: "Agent profiles unavailable".to_string(), dismiss: move |_| failure.set(None) } }
            if listed.profiles.is_empty() && listed.problems.is_empty() && editing().is_none() {
                Text { tone: TextTone::Muted, "No profiles yet. Create one here to make a reusable, permission-narrowing preset for delegated conversations." }
            }
            for profile in listed.profiles {
                ProfileSummary { key: "{profile.id}", profile: profile.clone(), onedit: move |_| editing.set(Some(Editing::Existing(Box::new(profile.clone())))) }
            }
            Problems { problems: listed.problems }
            match editing() {
                Some(Editing::New) => rsx! {
                    ProfileEditor { initial: None, onclose: move |_| editing.set(None),
                        onsaved: move |_| { editing.set(None); reload(); } }
                },
                Some(Editing::Existing(profile)) => rsx! {
                    ProfileEditor { key: "{profile.id}:{profile.digest}", initial: Some(*profile),
                        onclose: move |_| editing.set(None),
                        onsaved: move |_| { editing.set(None); reload(); } }
                },
                None => rsx! {},
            }
        }
        CardFooter {
            Button { variant: ButtonVariant::Primary, onclick: move |_| editing.set(Some(Editing::New)),
                Icon { name: IconName::Plus, size: IconSize::Sm } "New profile" }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| reload(), "Refresh" }
        }
    } }
}

/// One listed profile, with the mode, model and capabilities it narrows to.
#[component]
fn ProfileSummary(profile: AgentProfile, onedit: EventHandler<()>) -> Element {
    rsx! { Stack {
        Cluster { strong { "{profile.name}" } code { "{profile.id}" } }
        if let Some(description) = &profile.description { Text { tone: TextTone::Muted, "{description}" } }
        Cluster {
            Badge { tone: BadgeTone::Accent, {profile.mode.map(|m| m.label()).unwrap_or("Any mode")} }
            Badge { {match (&profile.model, &profile.connection) {
                (Some(model), Some(connection)) => format!("{model} on {connection}"),
                (Some(model), None) => model.clone(),
                _ => "Any permitted model".into(),
            }} }
            match &profile.capabilities {
                None => rsx! { Badge { "Capabilities as requested" } },
                Some(set) if set.is_empty() => rsx! { Badge { "No capabilities" } },
                Some(set) => rsx! { for capability in set.iter().copied() { Badge { key: "{capability:?}", tone: BadgeTone::Info, "{capability.label()}" } } },
            }
        }
        if !profile.instructions.is_empty() {
            Disclosure { summary: rsx! { "Instructions" }, blockquote { class: "a206-quote", "{profile.instructions}" } }
        }
        Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, onclick: move |_| onedit.call(()),
            Icon { name: IconName::Edit, size: IconSize::Sm } "Edit profile"
        }
    } }
}

#[component]
fn ProfileEditor(
    initial: Option<AgentProfile>,
    onclose: EventHandler<()>,
    onsaved: EventHandler<()>,
) -> Element {
    let field = |read: fn(&AgentProfile) -> Option<String>| {
        initial.as_ref().and_then(read).unwrap_or_default()
    };
    let id = use_signal(|| field(|p| Some(p.id.clone())));
    let name = use_signal(|| field(|p| Some(p.name.clone())));
    let description = use_signal(|| field(|p| p.description.clone()));
    let mut mode = use_signal(|| field(|p| p.mode.map(|m| m.label().to_owned())));
    let mut model = use_signal(|| field(|p| p.model.clone()));
    let mut connection = use_signal(|| field(|p| p.connection.clone()));
    let mut instructions = use_signal(|| field(|p| Some(p.instructions.clone())));
    let limit = use_signal(|| initial.as_ref().is_some_and(|p| p.capabilities.is_some()));
    let capabilities = use_signal(|| {
        initial
            .as_ref()
            .and_then(|p| p.capabilities.clone())
            .unwrap_or_default()
    });
    let busy = use_signal(|| false);
    let failure = use_signal(|| None::<ErrorReport>);
    let mode_value = use_memo(move || Some(mode()));
    let creating = initial.is_none();
    let expected_digest = initial.map(|p| p.digest);
    let ready = identity_valid(&id(), &name(), &description(), &instructions())
        && (connection().trim().is_empty() || !model().trim().is_empty());

    rsx! { Card { variant: CardVariant::Subtle,
        CardHeader {
            CardTitle { if creating { "Create agent profile" } else { "Edit agent profile" } }
            CardSubtitle { "Profiles are saved by the gateway. Their mode, model and capabilities can only narrow the delegating conversation's grants." }
        }
        CardBody {
            SaveFailure { failure, title: "Profile was not saved" }
            GridAuto {
                IdentityFields { creating, kind: "Profile", id_hint: "Lowercase letters, digits, hyphens and underscores; used in team references.", id_placeholder: "e.g. reviewer", purpose: "What this profile is for", id, name, description }
                Field { label: rsx! { "Mode" }, hint: rsx! { "An optional fixed mode. The delegating conversation still controls the permitted model and capabilities." },
                    Select { label: name!("Profile mode"), value: ReadSignal::from(mode_value), placeholder: "Any permitted mode",
                        options: std::iter::once(SelectChoice::new("", "Any permitted mode"))
                            .chain(Mode::ALL.into_iter().map(|m| SelectChoice::new(m.label(), m.label())))
                            .collect(),
                        onchange: move |value: String| mode.set(value) }
                }
                Field { label: rsx! { "Model name" }, hint: rsx! { "Optional exact name as reported by a connected provider. It cannot add a model to the parent's allowed list." },
                    Input { value: ReadSignal::from(model), oninput: move |value| model.set(value), placeholder: "Any model the parent allows" }
                }
                Field { label: rsx! { "Connection label" }, hint: rsx! { "Optional; use it only when multiple connections report the same model name." },
                    Input { value: ReadSignal::from(connection), oninput: move |value| connection.set(value), placeholder: "Optional connection name" }
                }
            }
            CapabilityLimit { limit, capabilities }
            Field { label: rsx! { "Additional instructions" }, hint: rsx! { "Added to the delegated agent's prompt. Do not put credentials here." },
                Textarea { value: ReadSignal::from(instructions), oninput: move |value| instructions.set(value), rows: "5" }
            }
            if !ready {
                Text { tone: TextTone::Muted, "Check the profile ID, required name, field length limits and model/connection pairing before saving." }
            }
        }
        CardFooter {
            EditorActions { ready, busy, label: "Save profile", onclose,
                onsave: move |_| {
                    let draft = AgentProfileDraft {
                        id: id().trim().to_owned(),
                        name: name().trim().to_owned(),
                        description: optional(&description()),
                        mode: profile_mode(&mode()),
                        model: optional(&model()),
                        connection: optional(&connection()),
                        capabilities: limit().then_some(capabilities()),
                        instructions: instructions(),
                    };
                    let expected_digest = expected_digest.clone();
                    save(Command::SaveAgentProfile { draft, expected_digest }, "agent profile", busy, failure, onsaved);
                }
            }
        }
    } }
}

/// Whether the profile limits capabilities, and to which.
#[component]
fn CapabilityLimit(
    limit: Signal<bool>,
    capabilities: Signal<BTreeSet<a206_core::Capability>>,
) -> Element {
    let (mut limit, mut capabilities) = (limit, capabilities);
    let options = Mode::ALL
        .into_iter()
        .flat_map(Mode::ceiling)
        .collect::<BTreeSet<_>>();
    rsx! { Stack {
        Toggle { label: rsx! { "Limit this profile's capabilities" }, selected: limit(), onchange: move |value| limit.set(value) }
        Text { tone: TextTone::Muted, "When unchecked, the profile adds no capability limit; the parent's grant and the selected mode still apply. When checked, only the selected capabilities may be passed through." }
        if limit() {
            GridAuto {
                for capability in options {
                    Toggle { key: "{capability:?}", label: rsx! { "{capability.label()}" },
                        selected: capabilities().contains(&capability),
                        onchange: move |enabled: bool| {
                            let mut selected = capabilities();
                            if enabled { selected.insert(capability); } else { selected.remove(&capability); }
                            capabilities.set(selected);
                        }
                    }
                }
            }
        }
    } }
}

/// Creates a delegated conversation of `thread`, from a profile if chosen.
#[component]
pub(crate) fn Delegate(thread: Uuid) -> Element {
    let state = use_context::<State>();
    let mut profiles = use_signal(AgentProfiles::default);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut chosen = use_signal(|| None::<String>);
    use_hook(move || {
        spawn(async move {
            match load_profiles().await {
                Ok(list) => profiles.set(list),
                Err(report) => failure.set(Some(report)),
            }
        });
    });
    // Read when the snapshot changes; the form renders again only when the
    // permitted models or the connections do.
    let allowed = crate::use_thread_with(thread, |t, snapshot| {
        (
            t.subagent_models.clone(),
            snapshot.settings.providers.clone(),
        )
    });
    let Some((permitted, providers)) = allowed() else {
        return rsx! {};
    };
    let listed = profiles();
    let selected_id = chosen();
    let (profile, selection_failure) = match selected(&listed, selected_id.as_deref()) {
        Ok(profile) => (profile.cloned(), None),
        Err(report) => (None, Some(report)),
    };
    let request = if selection_failure.is_none() {
        delegation(profile.as_ref(), &permitted, &providers)
    } else {
        None
    };
    let mut choices: Vec<SelectChoice> = std::iter::once(SelectChoice::new("", "No profile"))
        .chain(
            listed
                .profiles
                .iter()
                .map(|p| SelectChoice::new(p.id.clone(), p.name.clone())),
        )
        .collect();
    if selection_failure.is_some()
        && let Some(id) = &selected_id
    {
        choices.push(SelectChoice::new(id.clone(), format!("{id} (unavailable)")));
    }
    let title = profile
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "Delegated task".into());
    let id = selected_id;
    rsx! { Stack {
        if let Some(report) = failure() { ErrorNotice { report, title: "Agent profiles unavailable".to_string(), dismiss: move |_| failure.set(None) } }
        if let Some(report) = selection_failure { ErrorNotice { report, title: "Selected profile unavailable".to_string() } }
        if !listed.profiles.is_empty() || id.is_some() {
            Field { label: rsx! { "Agent profile" },
                Select { label: name!("Agent profile for the delegated conversation"), value: ReadSignal::from(chosen), options: choices,
                    onchange: move |id: String| chosen.set((!id.is_empty()).then_some(id)) }
            }
        }
        if profile.is_some() && request.is_none() {
            Text { tone: TextTone::Muted, "This profile must match exactly one permitted model connection. Check its model and connection settings." }
        }
        Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, disabled: request.is_none(), onclick: move |_| {
            if let Some((mode, model)) = request.clone() {
                let command = match id.clone() {
                    Some(profile) => Command::CreateProfileSubagent { parent: thread, title: title.clone(), mode, model, requested: Default::default(), profile },
                    None => Command::CreateSubagent { parent: thread, title: title.clone(), mode, model, requested: Default::default() },
                };
                dispatch(state, command);
            }
        }, "Create delegated conversation" }
    } }
}

#[cfg(test)]
mod tests;
