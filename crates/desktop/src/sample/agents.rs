//! The sample's agents, helper profiles, teams, skills and paired gateways,
//! and the offer to turn the profiles into agents.
use super::{id, name};
use a206_core::agents::ThreadAgent;
use a206_core::migration::{
    AgentSource, MigrationNote, MigrationPlan, PlannedAgent, PlannedConversation,
};
use a206_core::peers::Peer;
use a206_core::{
    Agent, AgentDraft, AgentModel, AgentProfile, AgentProfiles, AgentSummary, AgentTeam,
    AgentTeams, Agents, Capability, Command, Function, InstructionFile, InstructionStatus, Mode,
    PersonalityProposal, Reply, SkillSummary, Snapshot,
};
use std::collections::BTreeSet;

fn agents(snapshot: &Snapshot) -> Vec<Agent> {
    let model = AgentModel::suggested(snapshot);
    let agent = |id: &str, name: &str, role: &str| Agent {
        definition: AgentDraft {
            id: id.to_owned(),
            name: name.to_owned(),
            role: role.to_owned(),
            function: Function::Code,
            model: model.clone(),
            ..AgentDraft::blank()
        },
        digest: super::name("digest"),
    };
    let ivo = agent("ivo", "Ivo", "Releases: builds, signs and publishes them.");
    let mut mara = agent("mara", "Mara", "Reviews what the others change.");
    mara.definition.function = Function::Review;
    mara.definition.disabled = true;
    let mut rae = agent(
        "rae",
        "Rae",
        "The desktop app: its pages, themes and tests. Not the gateway.",
    );
    let definition = &mut rae.definition;
    definition.personality = Some(
        "Curious and direct. Says what is **not** done before what is.\n\nLikes a small change that can be tried right away."
            .to_owned(),
    );
    definition.instructions =
        "- Try every change in a dark and a light theme\n- Ask before adding a dependency"
            .to_owned();
    definition.effort = Some("high".to_owned());
    definition.helper_models.extend(model.clone());
    definition.everywhere = BTreeSet::from([Capability::Web]);
    definition.reviewers = vec!["mara".to_owned()];
    definition.routes = vec!["ivo".to_owned()];
    definition.skills = vec!["screenshots".to_owned()];
    definition.max_active = 2;
    vec![ivo, mara, rae]
}

/// The project's default agent, as a conversation with it holds it.
pub fn staffed(snapshot: &Snapshot) -> Option<Box<ThreadAgent>> {
    let default = snapshot.staffing.iter().find(|staffing| staffing.default)?;
    let agents = agents(snapshot);
    let agent = agents
        .iter()
        .find(|agent| agent.definition.id == default.agent)?;
    Some(Box::new(ThreadAgent::from(agent)))
}

fn summary(agent: &Agent) -> AgentSummary {
    let definition = &agent.definition;
    AgentSummary {
        id: definition.id.clone(),
        name: definition.name.clone(),
        function: definition.function,
        avatar: definition.avatar.clone(),
        disabled: definition.disabled,
        digest: agent.digest.clone(),
    }
}

fn profiles() -> AgentProfiles {
    let profile = |id: &str, name: &str, description: &str| AgentProfile {
        id: id.to_owned(),
        name: name.to_owned(),
        description: Some(description.to_owned()),
        mode: Some(Mode::Code),
        model: None,
        connection: None,
        capabilities: None,
        instructions: String::new(),
        digest: super::name("digest"),
    };
    let mut reviewer = profile("reviewer", "Reviewer", "Reads changes and finds faults");
    reviewer.mode = Some(Mode::Review);
    reviewer.capabilities = Some(BTreeSet::from([
        Capability::ReadWorkspace,
        Capability::GitRead,
    ]));
    reviewer.instructions = "Name the file and line of everything you find.".to_owned();
    AgentProfiles {
        profiles: vec![
            profile("builder", "Builder", "Writes code and its tests"),
            reviewer,
        ],
        problems: Vec::new(),
    }
}

fn teams() -> AgentTeams {
    AgentTeams {
        teams: vec![AgentTeam {
            id: "release".to_owned(),
            name: "Release crew".to_owned(),
            description: None,
            coordinator: "builder".to_owned(),
            members: vec!["reviewer".to_owned()],
            instructions: String::new(),
            digest: name("digest"),
        }],
        problems: Vec::new(),
    }
}

fn skills() -> Vec<SkillSummary> {
    [
        ("changelog", "Writes release notes from merged changes"),
        ("screenshots", "Captures every page in every theme"),
    ]
    .map(|(name, description)| SkillSummary {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        enabled: true,
        digest: Some(super::name("digest")),
        ..SkillSummary::default()
    })
    .into()
}

fn plan(snapshot: &Snapshot) -> MigrationPlan {
    let loose = snapshot
        .threads
        .iter()
        .find(|thread| thread.project.is_none());
    MigrationPlan {
        digest: name("digest"),
        agents: vec![PlannedAgent {
            draft: AgentDraft {
                id: "builder".to_owned(),
                name: "Builder".to_owned(),
                function: Function::Code,
                ..AgentDraft::blank()
            },
            source: AgentSource::Profile {
                profile: "builder".to_owned(),
                coordinates: vec!["release".to_owned()],
                member_of: Vec::new(),
            },
        }],
        staffing: snapshot.staffing.iter().take(1).cloned().collect(),
        conversations: vec![PlannedConversation {
            conversation: id(),
            title: "Port the settings pages".to_owned(),
            agent: "builder".to_owned(),
        }],
        notes: loose
            .map(|thread| MigrationNote::NoProject {
                conversation: thread.id,
                title: thread.title.clone(),
            })
            .into_iter()
            .collect(),
        old_files: Vec::new(),
    }
}

/// What the gateway answers about its agents.
pub fn answers(snapshot: &Snapshot) -> impl Fn(&Command) -> Option<Reply> + 'static {
    let agents = agents(snapshot);
    let plan = plan(snapshot);
    let laptop = Peer {
        name: "laptop".to_owned(),
        key: name("key"),
        fingerprint: name("fingerprint"),
        paired_at: 0,
    };
    move |command| {
        Some(match command {
            Command::Agents => Reply::Agents(Agents {
                agents: agents.iter().map(summary).collect(),
                problems: Vec::new(),
            }),
            Command::Agent { id } => {
                let agent = agents.iter().find(|agent| agent.id() == id)?;
                Reply::Agent(Box::new(agent.clone()))
            }
            Command::AgentProfiles => Reply::AgentProfiles(profiles()),
            Command::AgentTeams => Reply::AgentTeams(teams()),
            Command::Skills => Reply::Skills(skills()),
            Command::Peers => Reply::Peers(vec![laptop.clone()]),
            Command::MigrationPlan => Reply::Migration(Box::new(plan.clone())),
            Command::PersonalityProposal { .. } => {
                let personality = "Patient. Explains a risk before taking it.".to_owned();
                Reply::PersonalityProposal(Box::new(PersonalityProposal {
                    agent: agents.last()?.clone(),
                    files: vec![InstructionFile {
                        path: "SOUL.md".to_owned(),
                        status: InstructionStatus::Included,
                        bytes: personality.len() as u64,
                        size: None,
                        sha256: None,
                        error: None,
                    }],
                    personality,
                }))
            }
            _ => return None,
        })
    }
}
