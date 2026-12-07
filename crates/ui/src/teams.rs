//! The user's agent teams: listed on the Modes page, and started from a
//! conversation's details. Teams and profiles are files in the gateway's
//! profile, so both read a fresh listing rather than the snapshot.
use crate::{State, call, dispatch, error::ErrorNotice};
use a206_core::{
    AgentProfiles, AgentTeam, AgentTeamDraft, AgentTeams, Command, ErrorKind, ErrorReport, Reply,
    profiles::{MAX_DESCRIPTION, MAX_INSTRUCTIONS, MAX_NAME, valid_id},
    teams::{MAX_MEMBERS, start},
};
use fc_dioxus::prelude::*;
use uuid::Uuid;

async fn load() -> Result<AgentTeams, ErrorReport> {
    decode(call(Command::AgentTeams).await?)
}
fn decode(reply: Reply) -> Result<AgentTeams, ErrorReport> {
    match reply {
        Reply::AgentTeams(teams) => Ok(teams),
        Reply::Error(report) => Err(report),
        _ => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "gateway did not list agent teams",
        )),
    }
}
async fn load_profiles() -> Result<AgentProfiles, ErrorReport> {
    match call(Command::AgentProfiles).await? {
        Reply::AgentProfiles(profiles) => Ok(profiles),
        Reply::Error(report) => Err(report),
        _ => Err(ErrorReport::new(
            ErrorKind::Protocol,
            "gateway did not list agent profiles",
        )),
    }
}

/// The teams on the Modes page, with any file that could not be used.
#[component]
pub(crate) fn AgentTeamsCard() -> Element {
    let mut teams = use_signal(AgentTeams::default);
    let mut profiles = use_signal(AgentProfiles::default);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut profiles_failure = use_signal(|| None::<ErrorReport>);
    let mut editing = use_signal(|| None::<TeamEditorState>);
    let reload = move || {
        spawn(async move {
            match load().await {
                Ok(list) => {
                    failure.set(None);
                    teams.set(list);
                }
                Err(report) => failure.set(Some(report)),
            }
            match load_profiles().await {
                Ok(list) => {
                    profiles_failure.set(None);
                    profiles.set(list);
                }
                Err(report) => profiles_failure.set(Some(report)),
            }
        });
    };
    use_hook(reload);
    let listed = teams();
    rsx! { Card { variant: CardVariant::Elevated,
        CardHeader { CardTitle { "Agent teams" } CardSubtitle { "A coordinator profile that hands tasks to member profiles. Starting a team never gives more than the conversation it starts from." } }
        CardBody {
            if let Some(report) = failure() { ErrorNotice { report, title: "Agent teams unavailable".to_string(), dismiss: move |_| failure.set(None) } }
            if let Some(report) = profiles_failure() { ErrorNotice { report, title: "Agent profiles unavailable for team editing".to_string(), dismiss: move |_| profiles_failure.set(None) } }
            if listed.teams.is_empty() && listed.problems.is_empty() && editing().is_none() {
                Text { tone: TextTone::Muted, "No teams yet. Create one here to coordinate delegated conversations using your existing agent profiles." }
            }
            for team in &listed.teams {
                Stack { key: "{team.id}",
                    Cluster { strong { "{team.name}" } code { "{team.id}" } }
                    if let Some(description) = &team.description { Text { tone: TextTone::Muted, "{description}" } }
                    Cluster {
                        Badge { tone: BadgeTone::Accent, "Coordinator: {team.coordinator}" }
                        for member in team.members.iter() { Badge { key: "{member}", tone: BadgeTone::Info, "{member}" } }
                    }
                    if !team.instructions.is_empty() {
                        Disclosure { summary: rsx! { "Shared instructions" }, blockquote { class: "a206-quote", "{team.instructions}" } }
                    }
                    Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary,
                        onclick: { let team = team.clone(); move |_| editing.set(Some(TeamEditorState::Existing(Box::new(team.clone())))) },
                        Icon { name: IconName::Edit, size: IconSize::Sm } "Edit team"
                    }
                }
            }
            for problem in &listed.problems {
                ErrorNotice { key: "{problem.file}", report: problem.error.clone(), title: format!("{} cannot be used", problem.file) }
            }
            match editing() {
                Some(TeamEditorState::New) => rsx! {
                    TeamEditor { initial: None, profiles: profiles(), onclose: move |_| editing.set(None),
                        onsaved: move |_| { editing.set(None); reload(); } }
                },
                Some(TeamEditorState::Existing(team)) => rsx! {
                    TeamEditor { key: "{team.id}:{team.digest}", initial: Some(*team), profiles: profiles(),
                        onclose: move |_| editing.set(None),
                        onsaved: move |_| { editing.set(None); reload(); } }
                },
                None => rsx! {},
            }
        }
        CardFooter {
            Button { variant: ButtonVariant::Primary, onclick: move |_| editing.set(Some(TeamEditorState::New)),
                Icon { name: IconName::Plus, size: IconSize::Sm } "New team" }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| reload(), "Refresh" }
        }
    } }
}

#[derive(Clone)]
enum TeamEditorState {
    New,
    Existing(Box<AgentTeam>),
}

#[component]
fn TeamEditor(
    initial: Option<AgentTeam>,
    profiles: AgentProfiles,
    onclose: EventHandler<()>,
    onsaved: EventHandler<()>,
) -> Element {
    let mut id = use_signal(|| initial.as_ref().map(|t| t.id.clone()).unwrap_or_default());
    let mut name = use_signal(|| initial.as_ref().map(|t| t.name.clone()).unwrap_or_default());
    let mut description = use_signal(|| {
        initial
            .as_ref()
            .and_then(|t| t.description.clone())
            .unwrap_or_default()
    });
    let mut coordinator = use_signal(|| {
        initial
            .as_ref()
            .map(|t| t.coordinator.clone())
            .unwrap_or_default()
    });
    let mut members = use_signal(|| {
        initial
            .as_ref()
            .map(|t| t.members.clone())
            .unwrap_or_default()
    });
    let mut instructions = use_signal(|| {
        initial
            .as_ref()
            .map(|t| t.instructions.clone())
            .unwrap_or_default()
    });
    let mut busy = use_signal(|| false);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let creating = initial.is_none();
    let expected_digest = initial.as_ref().map(|t| t.digest.clone());
    let coordinator_value = use_memo(move || Some(coordinator()));
    let available_profiles = profiles.profiles;
    let selected_coordinator = coordinator();
    let mut coordinator_choices = available_profiles
        .iter()
        .map(|profile| SelectChoice::new(profile.id.clone(), profile.name.clone()))
        .collect::<Vec<_>>();
    if !selected_coordinator.is_empty()
        && !available_profiles
            .iter()
            .any(|profile| profile.id == selected_coordinator)
    {
        coordinator_choices.insert(
            0,
            SelectChoice::new(
                selected_coordinator.clone(),
                format!("{selected_coordinator} · unavailable"),
            ),
        );
    }
    let mut member_choices = available_profiles
        .iter()
        .filter(|profile| profile.id != selected_coordinator)
        .map(|profile| {
            (
                profile.id.clone(),
                profile.name.clone(),
                members().contains(&profile.id),
                members().len() >= MAX_MEMBERS,
                true,
            )
        })
        .collect::<Vec<_>>();
    for member in members()
        .into_iter()
        .filter(|member| member != &selected_coordinator)
        .filter(|member| {
            !available_profiles
                .iter()
                .any(|profile| profile.id == *member)
        })
    {
        member_choices.push((member.clone(), member, true, true, false));
    }
    let invalid = !valid_id(id().trim())
        || name().trim().is_empty()
        || name().trim().len() > MAX_NAME
        || description().trim().len() > MAX_DESCRIPTION
        || instructions().len() > MAX_INSTRUCTIONS
        || members().is_empty()
        || members().len() > MAX_MEMBERS
        || selected_coordinator.is_empty()
        || !available_profiles
            .iter()
            .any(|p| p.id == selected_coordinator)
        || members().iter().any(|member| {
            member == &selected_coordinator || !available_profiles.iter().any(|p| p.id == *member)
        });

    rsx! { Card { variant: CardVariant::Subtle,
        CardHeader {
            CardTitle { if creating { "Create agent team" } else { "Edit agent team" } }
            CardSubtitle { "A team starts with its coordinator profile. Members can only be delegated from the listed profiles; each remains limited by the parent conversation's grants." }
        }
        CardBody {
            if let Some(report) = failure() {
                ErrorNotice { report, title: "Team was not saved".to_string() }
                Text { tone: TextTone::Muted, "If this is a conflict, refresh the list and reopen the latest version before editing." }
            }
            if available_profiles.is_empty() {
                Alert { title: rsx! { "Create agent profiles first" },
                    "A team needs a coordinator and at least one member profile. Create usable profiles in the Agent profiles section above, then refresh this section."
                }
            }
            GridAuto {
                if creating {
                    Field { label: rsx! { "Team ID" }, hint: rsx! { "Lowercase letters, digits, hyphens and underscores." },
                        Input { value: ReadSignal::from(id), oninput: move |value| id.set(value), placeholder: "e.g. research" }
                    }
                } else {
                    Field { label: rsx! { "Team ID" }, code { "{id}" } }
                }
                Field { label: rsx! { "Name" }, Input { value: ReadSignal::from(name), oninput: move |value| name.set(value), placeholder: "A short name" } }
                Field { label: rsx! { "Description" }, Input { value: ReadSignal::from(description), oninput: move |value| description.set(value), placeholder: "What this team is for" } }
                Field { label: rsx! { "Coordinator profile" },
                    Select { label: name!("Coordinator profile"), value: ReadSignal::from(coordinator_value),
                        placeholder: "Choose a coordinator",
                        options: coordinator_choices,
                        onchange: move |value: String| {
                            coordinator.set(value.clone());
                            members.write().retain(|member| member != &value);
                        }
                    }
                }
            }
            Field { label: rsx! { "Member profiles" }, hint: rsx! { "Select at least one. The coordinator cannot also be a member; member profiles are passed to the coordinator as its delegation options." },
                GridAuto {
                    for (profile_id, profile_name, selected, at_limit, available) in member_choices {
                        TeamMemberToggle {
                            key: "{profile_id}",
                            profile_id: profile_id.clone(),
                            profile_name,
                            selected,
                            at_limit,
                            available,
                            onchange: {
                                let profile_id = profile_id.clone();
                                move |enabled: bool| {
                                    let mut selected = members();
                                    if enabled && selected.len() < MAX_MEMBERS && !selected.contains(&profile_id) {
                                        selected.push(profile_id.clone());
                                    } else if !enabled {
                                        selected.retain(|member| member != &profile_id);
                                    }
                                    members.set(selected);
                                }
                            }
                        }
                    }
                }
            }
            Field { label: rsx! { "Shared instructions" }, hint: rsx! { "Added to the coordinator and every member's prompt. Do not put credentials here." },
                Textarea { value: ReadSignal::from(instructions), oninput: move |value| instructions.set(value), rows: "5" }
            }
            if invalid {
                Text { tone: TextTone::Muted, "Choose a valid team ID and name, an available coordinator, and between one and the supported maximum number of distinct member profiles." }
            }
        }
        CardFooter {
            Button { variant: ButtonVariant::Primary,
                availability: if invalid || busy() { Availability::Disabled } else { Availability::Enabled },
                onclick: move |_| {
                    failure.set(None);
                    busy.set(true);
                    let draft = AgentTeamDraft {
                        id: id().trim().to_owned(),
                        name: name().trim().to_owned(),
                        description: (!description().trim().is_empty()).then(|| description().trim().to_owned()),
                        coordinator: coordinator(),
                        members: members(),
                        instructions: instructions(),
                    };
                    let expected_digest = expected_digest.clone();
                    spawn(async move {
                        let result = call(Command::SaveAgentTeam { draft, expected_digest }).await;
                        match result {
                            Ok(Reply::Ok) => onsaved.call(()),
                            Ok(Reply::Error(report)) => failure.set(Some(report)),
                            Ok(_) => failure.set(Some(ErrorReport::new(ErrorKind::Protocol, "gateway returned an unexpected response while saving an agent team"))),
                            Err(report) => failure.set(Some(report)),
                        }
                        busy.set(false);
                    });
                },
                if busy() { "Saving…" } else { "Save team" }
            }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| onclose.call(()), "Cancel" }
        }
    } }
}

#[component]
fn TeamMemberToggle(
    profile_id: String,
    profile_name: String,
    selected: bool,
    at_limit: bool,
    available: bool,
    onchange: EventHandler<bool>,
) -> Element {
    let checked = use_memo(use_reactive!(|selected| if selected {
        CheckState::On
    } else {
        CheckState::Off
    }));
    let label = if available {
        rsx! { "{profile_name} · {profile_id}" }
    } else {
        rsx! { "{profile_id} · unavailable — uncheck to remove" }
    };
    rsx! { Checkbox {
        label,
        checked: ReadSignal::from(checked),
        availability: if selected || !at_limit { Availability::Enabled } else { Availability::Disabled },
        onchange: move |value| onchange.call(value)
    } }
}

/// Starts a team on `thread`, which must not already belong to one.
#[component]
pub(crate) fn StartTeam(thread: Uuid) -> Element {
    let state = use_context::<State>();
    let mut teams = use_signal(AgentTeams::default);
    let mut profiles = use_signal(AgentProfiles::default);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut chosen = use_signal(|| None::<String>);
    use_hook(move || {
        spawn(async move {
            match load().await {
                Ok(list) => teams.set(list),
                Err(report) => failure.set(Some(report)),
            }
            match load_profiles().await {
                Ok(list) => profiles.set(list),
                Err(report) => failure.set(Some(report)),
            }
        });
    });
    // Read when the snapshot changes; the form renders again only when the
    // conversation's settings or the connections do, not its messages.
    let read = crate::use_thread_with(thread, |t, snapshot| {
        (
            crate::without_messages(t),
            snapshot.settings.providers.clone(),
        )
    });
    let Some((parent, providers)) = read() else {
        return rsx! {};
    };
    let listed = teams();
    if parent.team.is_some() || (listed.teams.is_empty() && failure().is_none()) {
        return rsx! {};
    }
    let team = chosen().and_then(|id| listed.get(&id).cloned());
    let request = team
        .as_ref()
        .and_then(|t| start(t, &parent, &profiles(), &providers));
    let choices: Vec<SelectChoice> = std::iter::once(SelectChoice::new("", "Choose a team"))
        .chain(
            listed
                .teams
                .iter()
                .map(|t| SelectChoice::new(t.id.clone(), t.name.clone())),
        )
        .collect();
    rsx! { Stack {
        if let Some(report) = failure() { ErrorNotice { report, title: "Agent teams unavailable".to_string(), dismiss: move |_| failure.set(None) } }
        Field { label: rsx! { "Agent team" },
            Select { label: name!("Agent team to start from this conversation"), value: ReadSignal::from(chosen), options: choices,
                onchange: move |id: String| chosen.set((!id.is_empty()).then_some(id)) }
        }
        if team.is_some() && request.is_none() {
            Text { tone: TextTone::Muted, "This team's coordinator profile is unavailable, or does not match exactly one of this conversation's subagent models." }
        }
        Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, disabled: request.is_none(), onclick: move |_| {
            if let Some(command) = request.clone() {
                dispatch(state, command);
            }
        }, "Start team" }
    } }
}

#[cfg(test)]
mod tests;
