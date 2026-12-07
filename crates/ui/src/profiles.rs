//! The user's agent profiles: listed on the Modes page, and offered when
//! creating a delegated conversation. Profiles are files in the gateway's
//! profile, so both read a fresh listing rather than the snapshot.
use crate::{State, call, dispatch, error::ErrorNotice};
use a206_core::{
    AgentProfile, AgentProfileDraft, AgentProfiles, Capability, Command, ErrorKind, ErrorReport,
    Mode, Reply,
    profiles::{MAX_DESCRIPTION, MAX_INSTRUCTIONS, MAX_NAME, valid_id},
};
use fc_dioxus::prelude::*;
use std::collections::BTreeSet;
use uuid::Uuid;

pub(crate) async fn load() -> Result<AgentProfiles, ErrorReport> {
    decode_profiles(call(Command::AgentProfiles).await?)
}
fn decode_profiles(reply: Reply) -> Result<AgentProfiles, ErrorReport> {
    match reply {
        Reply::AgentProfiles(profiles) => Ok(profiles),
        Reply::Error(report) => Err(report),
        _ => Err(ErrorReport::new(
            a206_core::ErrorKind::Protocol,
            "gateway did not list agent profiles",
        )),
    }
}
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
    let mut editing = use_signal(|| None::<ProfileEditorState>);
    let reload = move || {
        spawn(async move {
            match load().await {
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
            for profile in &listed.profiles {
                Stack { key: "{profile.id}",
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
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary,
                        onclick: { let profile = profile.clone(); move |_| editing.set(Some(ProfileEditorState::Existing(Box::new(profile.clone())))) },
                        Icon { name: IconName::Edit, size: IconSize::Sm } "Edit profile"
                    }
                }
            }
            for problem in &listed.problems {
                ErrorNotice { key: "{problem.file}", report: problem.error.clone(), title: format!("{} cannot be used", problem.file) }
            }
            match editing() {
                Some(ProfileEditorState::New) => rsx! {
                    ProfileEditor { initial: None, onclose: move |_| editing.set(None),
                        onsaved: move |_| { editing.set(None); reload(); } }
                },
                Some(ProfileEditorState::Existing(profile)) => rsx! {
                    ProfileEditor { key: "{profile.id}:{profile.digest}", initial: Some(*profile),
                        onclose: move |_| editing.set(None),
                        onsaved: move |_| { editing.set(None); reload(); } }
                },
                None => rsx! {},
            }
        }
        CardFooter {
            Button { variant: ButtonVariant::Primary, onclick: move |_| editing.set(Some(ProfileEditorState::New)),
                Icon { name: IconName::Plus, size: IconSize::Sm } "New profile" }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| reload(), "Refresh" }
        }
    } }
}

#[derive(Clone)]
enum ProfileEditorState {
    New,
    Existing(Box<AgentProfile>),
}

#[component]
fn ProfileEditor(
    initial: Option<AgentProfile>,
    onclose: EventHandler<()>,
    onsaved: EventHandler<()>,
) -> Element {
    let mut id = use_signal(|| initial.as_ref().map(|p| p.id.clone()).unwrap_or_default());
    let mut name = use_signal(|| initial.as_ref().map(|p| p.name.clone()).unwrap_or_default());
    let mut description = use_signal(|| {
        initial
            .as_ref()
            .and_then(|p| p.description.clone())
            .unwrap_or_default()
    });
    let mut mode = use_signal(|| {
        initial
            .as_ref()
            .and_then(|p| p.mode)
            .map(|m| m.label().to_owned())
            .unwrap_or_default()
    });
    let mut model = use_signal(|| {
        initial
            .as_ref()
            .and_then(|p| p.model.clone())
            .unwrap_or_default()
    });
    let mut connection = use_signal(|| {
        initial
            .as_ref()
            .and_then(|p| p.connection.clone())
            .unwrap_or_default()
    });
    let mut instructions = use_signal(|| {
        initial
            .as_ref()
            .map(|p| p.instructions.clone())
            .unwrap_or_default()
    });
    let mut limit_capabilities =
        use_signal(|| initial.as_ref().is_some_and(|p| p.capabilities.is_some()));
    let mut capabilities = use_signal(|| {
        initial
            .as_ref()
            .and_then(|p| p.capabilities.clone())
            .unwrap_or_default()
    });
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mode_value = use_memo(move || Some(mode()));
    let limit_checked = use_memo(move || {
        if limit_capabilities() {
            CheckState::On
        } else {
            CheckState::Off
        }
    });
    let creating = initial.is_none();
    let expected_digest = initial.as_ref().map(|p| p.digest.clone());
    let capability_options = Mode::ALL
        .into_iter()
        .flat_map(Mode::ceiling)
        .collect::<BTreeSet<_>>();
    let invalid = !valid_id(id().trim())
        || name().trim().is_empty()
        || name().trim().len() > MAX_NAME
        || description().trim().len() > MAX_DESCRIPTION
        || instructions().len() > MAX_INSTRUCTIONS
        || (!connection().trim().is_empty() && model().trim().is_empty());

    rsx! { Card { variant: CardVariant::Subtle,
        CardHeader {
            CardTitle { if creating { "Create agent profile" } else { "Edit agent profile" } }
            CardSubtitle { "Profiles are saved by the gateway. Their mode, model and capabilities can only narrow the delegating conversation's grants." }
        }
        CardBody {
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Profile was not saved".to_string() }
                Text { tone: TextTone::Muted, "If this is a conflict, refresh the list and reopen the latest version before editing." }
            }
            GridAuto {
                if creating {
                    Field { label: rsx! { "Profile ID" }, hint: rsx! { "Lowercase letters, digits, hyphens and underscores; used in team references." },
                        Input { value: ReadSignal::from(id), oninput: move |value| id.set(value), placeholder: "e.g. reviewer" }
                    }
                } else {
                    Field { label: rsx! { "Profile ID" }, code { "{id}" } }
                }
                Field { label: rsx! { "Name" }, Input { value: ReadSignal::from(name), oninput: move |value| name.set(value), placeholder: "A short name" } }
                Field { label: rsx! { "Description" }, Input { value: ReadSignal::from(description), oninput: move |value| description.set(value), placeholder: "What this profile is for" } }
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
            Stack {
                Checkbox { label: rsx! { "Limit this profile's capabilities" }, checked: ReadSignal::from(limit_checked),
                    onchange: move |value| limit_capabilities.set(value) }
                Text { tone: TextTone::Muted, "When unchecked, the profile adds no capability limit; the parent's grant and the selected mode still apply. When checked, only the selected capabilities may be passed through." }
                if limit_capabilities() {
                    GridAuto {
                        for capability in capability_options.iter().copied() {
                            CapabilityToggle { key: "{capability:?}", capability,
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
            }
            Field { label: rsx! { "Additional instructions" }, hint: rsx! { "Added to the delegated agent's prompt. Do not put credentials here." },
                Textarea { value: ReadSignal::from(instructions), oninput: move |value| instructions.set(value), rows: "5" }
            }
            if invalid {
                Text { tone: TextTone::Muted, "Check the profile ID, required name, field length limits and model/connection pairing before saving." }
            }
        }
        CardFooter {
            Button { variant: ButtonVariant::Primary,
                availability: if invalid || busy() { Availability::Disabled } else { Availability::Enabled },
                onclick: move |_| {
                    failure.set(None);
                    busy.set(true);
                    let draft = AgentProfileDraft {
                        id: id().trim().to_owned(),
                        name: name().trim().to_owned(),
                        description: (!description().trim().is_empty()).then(|| description().trim().to_owned()),
                        mode: profile_mode(&mode()),
                        model: (!model().trim().is_empty()).then(|| model().trim().to_owned()),
                        connection: (!connection().trim().is_empty()).then(|| connection().trim().to_owned()),
                        capabilities: limit_capabilities().then_some(capabilities()),
                        instructions: instructions(),
                    };
                    let expected_digest = expected_digest.clone();
                    spawn(async move {
                        let result = call(Command::SaveAgentProfile { draft, expected_digest }).await;
                        match result {
                            Ok(Reply::Ok) => onsaved.call(()),
                            Ok(Reply::Error(report)) => failure.set(Some(report)),
                            Ok(_) => failure.set(Some(ErrorReport::new(ErrorKind::Protocol, "gateway returned an unexpected response while saving an agent profile"))),
                            Err(report) => failure.set(Some(report)),
                        }
                        busy.set(false);
                    });
                },
                if busy() { "Saving…" } else { "Save profile" }
            }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| onclose.call(()), "Cancel" }
        }
    } }
}

#[component]
fn CapabilityToggle(
    capability: Capability,
    selected: bool,
    onchange: EventHandler<bool>,
) -> Element {
    let checked = use_memo(use_reactive!(|selected| if selected {
        CheckState::On
    } else {
        CheckState::Off
    }));
    rsx! { Checkbox {
        label: rsx! { "{capability.label()}" },
        checked: ReadSignal::from(checked),
        onchange: move |value| onchange.call(value)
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
            match load().await {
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
