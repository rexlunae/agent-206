//! The user's agent teams: listed on the Modes page, and started from a
//! conversation's details. Teams and profiles are files in the gateway's
//! profile, so both read a fresh listing rather than the snapshot.
use crate::{
    State,
    agent_files::{
        Editing, EditorActions, IdentityFields, Problems, SaveFailure, Toggle, identity_valid,
        load_profiles, optional, save,
    },
    call, dispatch,
    error::ErrorNotice,
};
use a206_core::{
    AgentProfile, AgentProfiles, AgentTeam, AgentTeamDraft, AgentTeams, Command, ErrorKind,
    ErrorReport, Reply,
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

/// The teams on the Modes page, with any file that could not be used.
#[component]
pub(crate) fn AgentTeamsCard() -> Element {
    let mut teams = use_signal(AgentTeams::default);
    let mut profiles = use_signal(AgentProfiles::default);
    let mut failure = use_signal(|| None::<ErrorReport>);
    let mut profiles_failure = use_signal(|| None::<ErrorReport>);
    let mut editing = use_signal(|| None::<Editing<AgentTeam>>);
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
            for team in listed.teams {
                TeamSummary { key: "{team.id}", team: team.clone(), onedit: move |_| editing.set(Some(Editing::Existing(Box::new(team.clone())))) }
            }
            Problems { problems: listed.problems }
            match editing() {
                Some(Editing::New) => rsx! {
                    TeamEditor { initial: None, profiles: profiles(), onclose: move |_| editing.set(None),
                        onsaved: move |_| { editing.set(None); reload(); } }
                },
                Some(Editing::Existing(team)) => rsx! {
                    TeamEditor { key: "{team.id}:{team.digest}", initial: Some(*team), profiles: profiles(),
                        onclose: move |_| editing.set(None),
                        onsaved: move |_| { editing.set(None); reload(); } }
                },
                None => rsx! {},
            }
        }
        CardFooter {
            Button { variant: ButtonVariant::Primary, onclick: move |_| editing.set(Some(Editing::New)),
                Icon { name: IconName::Plus, size: IconSize::Sm } "New team" }
            Button { variant: ButtonVariant::Secondary, onclick: move |_| reload(), "Refresh" }
        }
    } }
}

/// One listed team, with its coordinator, members and instructions.
#[component]
fn TeamSummary(team: AgentTeam, onedit: EventHandler<()>) -> Element {
    rsx! { Stack {
        Cluster { strong { "{team.name}" } code { "{team.id}" } }
        if let Some(description) = &team.description { Text { tone: TextTone::Muted, "{description}" } }
        Cluster {
            Badge { tone: BadgeTone::Accent, "Coordinator: {team.coordinator}" }
            for member in team.members.iter() { Badge { key: "{member}", tone: BadgeTone::Info, "{member}" } }
        }
        if !team.instructions.is_empty() {
            Disclosure { summary: rsx! { "Shared instructions" }, blockquote { class: "a206-quote", "{team.instructions}" } }
        }
        Button { size: ButtonSize::Sm, variant: ButtonVariant::Secondary, onclick: move |_| onedit.call(()),
            Icon { name: IconName::Edit, size: IconSize::Sm } "Edit team"
        }
    } }
}

#[component]
fn TeamEditor(
    initial: Option<AgentTeam>,
    profiles: AgentProfiles,
    onclose: EventHandler<()>,
    onsaved: EventHandler<()>,
) -> Element {
    let field = |read: fn(&AgentTeam) -> String| initial.as_ref().map(read).unwrap_or_default();
    let id = use_signal(|| field(|t| t.id.clone()));
    let name = use_signal(|| field(|t| t.name.clone()));
    let description = use_signal(|| field(|t| t.description.clone().unwrap_or_default()));
    let mut coordinator = use_signal(|| field(|t| t.coordinator.clone()));
    let mut members = use_signal(|| {
        initial
            .as_ref()
            .map(|t| t.members.clone())
            .unwrap_or_default()
    });
    let mut instructions = use_signal(|| field(|t| t.instructions.clone()));
    let busy = use_signal(|| false);
    let failure = use_signal(|| None::<ErrorReport>);
    let creating = initial.is_none();
    let expected_digest = initial.map(|t| t.digest);
    let coordinator_value = use_memo(move || Some(coordinator()));
    let available = profiles.profiles;
    let chosen = coordinator();
    let listed = |id: &str| available.iter().any(|profile| profile.id == id);
    let mut coordinator_choices = available
        .iter()
        .map(|profile| SelectChoice::new(profile.id.clone(), profile.name.clone()))
        .collect::<Vec<_>>();
    if !chosen.is_empty() && !listed(&chosen) {
        coordinator_choices.insert(
            0,
            SelectChoice::new(chosen.clone(), format!("{chosen} · unavailable")),
        );
    }
    let ready = identity_valid(&id(), &name(), &description(), &instructions())
        && !members().is_empty()
        && members().len() <= MAX_MEMBERS
        && listed(&chosen)
        && members()
            .iter()
            .all(|member| member != &chosen && listed(member));

    rsx! { Card { variant: CardVariant::Subtle,
        CardHeader {
            CardTitle { if creating { "Create agent team" } else { "Edit agent team" } }
            CardSubtitle { "A team starts with its coordinator profile. Members can only be delegated from the listed profiles; each remains limited by the parent conversation's grants." }
        }
        CardBody {
            SaveFailure { failure, title: "Team was not saved" }
            if available.is_empty() {
                Alert { title: rsx! { "Create agent profiles first" },
                    "A team needs a coordinator and at least one member profile. Create usable profiles in the Agent profiles section above, then refresh this section."
                }
            }
            GridAuto {
                IdentityFields { creating, kind: "Team", id_hint: "Lowercase letters, digits, hyphens and underscores.", id_placeholder: "e.g. research", purpose: "What this team is for", id, name, description }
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
            MemberPicker { profiles: available.clone(), coordinator: chosen, members }
            Field { label: rsx! { "Shared instructions" }, hint: rsx! { "Added to the coordinator and every member's prompt. Do not put credentials here." },
                Textarea { value: ReadSignal::from(instructions), oninput: move |value| instructions.set(value), rows: "5" }
            }
            if !ready {
                Text { tone: TextTone::Muted, "Choose a valid team ID and name, an available coordinator, and between one and the supported maximum number of distinct member profiles." }
            }
        }
        CardFooter {
            EditorActions { ready, busy, label: "Save team", onclose,
                onsave: move |_| {
                    let draft = AgentTeamDraft {
                        id: id().trim().to_owned(),
                        name: name().trim().to_owned(),
                        description: optional(&description()),
                        coordinator: coordinator(),
                        members: members(),
                        instructions: instructions(),
                    };
                    let expected_digest = expected_digest.clone();
                    save(Command::SaveAgentTeam { draft, expected_digest }, "agent team", busy, failure, onsaved);
                }
            }
        }
    } }
}

/// The member profiles, other than the coordinator, up to the team limit.
/// A member whose profile is gone stays listed so it can be removed.
#[component]
fn MemberPicker(
    profiles: Vec<AgentProfile>,
    coordinator: String,
    members: Signal<Vec<String>>,
) -> Element {
    let mut members = members;
    let chosen = members();
    let full = chosen.len() >= MAX_MEMBERS;
    let mut choices = profiles
        .iter()
        .filter(|profile| profile.id != coordinator)
        .map(|profile| (profile.id.clone(), Some(profile.name.clone())))
        .collect::<Vec<_>>();
    choices.extend(
        chosen
            .iter()
            .filter(|member| **member != coordinator && !profiles.iter().any(|p| p.id == **member))
            .map(|member| (member.clone(), None)),
    );
    rsx! {
        Field { label: rsx! { "Member profiles" }, hint: rsx! { "Select at least one. The coordinator cannot also be a member; member profiles are passed to the coordinator as its delegation options." },
            GridAuto {
                for (profile_id, profile_name) in choices {
                    Toggle {
                        key: "{profile_id}",
                        label: match &profile_name {
                            Some(name) => rsx! { "{name} · {profile_id}" },
                            None => rsx! { "{profile_id} · unavailable — uncheck to remove" },
                        },
                        selected: chosen.contains(&profile_id),
                        availability: if chosen.contains(&profile_id) || !full { Availability::Enabled } else { Availability::Disabled },
                        onchange: move |enabled: bool| {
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
