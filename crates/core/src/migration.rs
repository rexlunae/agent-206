//! Moving agent profiles, teams and conversations without an agent over to
//! agents (AGT-080 – AGT-083). The gateway computes a [`MigrationPlan`]; the
//! user reviews it and applies exactly that plan, named by its digest; the
//! old profile and team files stay until the user confirms.
use crate::{AgentDraft, Id, Mode, Staffing};
use serde::{Deserialize, Serialize};

/// What applying the migration would do, as the user reviews it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationPlan {
    /// SHA-256 of everything below, hex encoded: applying names it, so only
    /// the plan the user reviewed is applied.
    pub digest: String,
    /// Agents to create, in creation order.
    pub agents: Vec<PlannedAgent>,
    /// Staffing records to add.
    pub staffing: Vec<Staffing>,
    /// Conversations to attach to an agent.
    pub conversations: Vec<PlannedConversation>,
    /// What the user must know: what is not migrated, and why.
    pub notes: Vec<MigrationNote>,
    /// Profile and team files already migrated, unchanged since, that wait
    /// for the user to confirm their removal (AGT-083).
    pub old_files: Vec<OldFile>,
}

impl MigrationPlan {
    /// Whether applying would change nothing.
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty() && self.staffing.is_empty() && self.conversations.is_empty()
    }
    /// Who is staffed and what is attached to them, in a sentence.
    pub fn staffing_words(&self) -> String {
        let records = match self.staffing.len() {
            1 => "1 agent is staffed".to_owned(),
            n => format!("{n} agents are staffed"),
        };
        let attached = match self.conversations.len() {
            1 => "1 conversation is attached".to_owned(),
            n => format!("{n} conversations are attached"),
        };
        format!(
            "{records} on their projects with exactly the access their conversations had, and {attached} to them."
        )
    }
}

/// Why a migrated file is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeptBecause {
    /// The agent it became (a team's: its coordinator's) no longer exists,
    /// so the file is the only copy left.
    AgentMissing,
    /// Work items not yet started are still assigned to it, and starting
    /// them reads it.
    WorkItems { count: usize },
    /// A team that stays reads it: its coordinator or a member.
    Team { team: String },
}

/// A migrated profile or team file, by its ID and the digest it had when
/// it was migrated; removing it removes only that exact file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OldFile {
    pub kind: OldFileKind,
    pub id: String,
    pub digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum OldFileKind {
    Profile,
    Team,
}

/// An agent the migration creates, and what it comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedAgent {
    pub draft: AgentDraft,
    pub source: AgentSource,
}
impl PlannedAgent {
    /// Where it comes from and what it is granted on every project (D-14).
    pub fn words(&self) -> String {
        if self.draft.everywhere.is_empty() {
            return self.source.to_string();
        }
        let labels: Vec<&str> = self.draft.everywhere.iter().map(|c| c.label()).collect();
        format!("{}. On every project: {}", self.source, labels.join(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentSource {
    /// An agent profile by its ID (AGT-080), with the teams it coordinates
    /// or belongs to (AGT-081).
    Profile {
        profile: String,
        coordinates: Vec<String>,
        member_of: Vec<String>,
    },
    /// The conversations of one mode that held the same authority, on
    /// every project where they did (AGT-082); it is staffed on each.
    Conversations { projects: Vec<Id>, mode: Mode },
}

/// A conversation the migration attaches to an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedConversation {
    pub conversation: Id,
    pub title: String,
    pub agent: String,
}

/// Something the migration leaves as it is, told to the user (AGT-082).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MigrationNote {
    /// A conversation outside any project stays a conversation without an
    /// agent: an agent works only where it is staffed.
    NoProject { conversation: Id, title: String },
    /// A profile is not migrated because an agent already uses its ID, or
    /// it changed after it was migrated.
    IdTaken { profile: String },
    /// A profile or team file could not be read, so it is not migrated.
    Unreadable { file: String, reason: String },
    /// A profile named no mode; its agent takes Chat's function.
    NoMode { profile: String },
    /// A team member's profile is missing, so the coordinator does not route
    /// to it.
    MissingMember { team: String, member: String },
    /// A project already staffs the most agents it may, so these
    /// conversations stay without an agent.
    ProjectFull { project: Id, conversations: usize },
    /// An agent's function does not allow these capabilities its profile
    /// listed, so its agent is created without them.
    Narrowed {
        agent: String,
        dropped: Vec<crate::Capability>,
    },
    /// An agent would not be a valid agent (for example, its profile's and
    /// team's instructions together are too long), so it is not created,
    /// and nothing of it is migrated.
    Invalid { agent: String, reason: String },
    /// The gateway already holds the most agents it may, so this one is not
    /// created, and nothing of it is migrated.
    NoRoom { agent: String },
    /// Another agent of this team is not created, so none of the team's
    /// agents is: a team is migrated whole or not at all.
    TeamIncomplete { team: String, agent: String },
    /// A migrated file is kept, not offered for removal.
    Kept {
        kind: OldFileKind,
        id: String,
        why: KeptBecause,
    },
}

/// Where a planned agent comes from, for the user.
impl std::fmt::Display for AgentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let words = match self {
            AgentSource::Profile {
                profile,
                coordinates,
                member_of,
            } => {
                let mut line = format!("From profile {profile}");
                if !coordinates.is_empty() {
                    line.push_str(&format!("; manages team {}", coordinates.join(", ")));
                }
                if !member_of.is_empty() {
                    line.push_str(&format!("; member of team {}", member_of.join(", ")));
                }
                line
            }
            AgentSource::Conversations { mode, projects } => match projects.len() {
                1 => format!("Carries the project's older {} conversations", mode.label()),
                n => format!(
                    "Carries the older {} conversations of {n} projects, staffed on each",
                    mode.label()
                ),
            },
        };
        f.write_str(&words)
    }
}

/// What stays as it is and why, for the user.
impl std::fmt::Display for MigrationNote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let words = match self {
            MigrationNote::NoProject { title, .. } => {
                format!("“{title}” stays without an agent: it is outside any project.")
            }
            MigrationNote::IdTaken { profile } => format!(
                "Profile {profile} is skipped: an agent has or had its ID, or it changed after it was moved."
            ),
            MigrationNote::Unreadable { file, reason } => {
                format!("{file} is skipped: it could not be read ({reason}).")
            }
            MigrationNote::NoMode { profile } => {
                format!("Profile {profile} names no mode, so its agent chats.")
            }
            MigrationNote::MissingMember { team, member } => {
                format!("Team {team} names {member}, which is not moved, so it is left out.")
            }
            MigrationNote::ProjectFull { conversations, .. } => format!(
                "{conversations} conversations stay without an agent: their project staffs the most agents it may."
            ),
            MigrationNote::Narrowed { agent, dropped } => {
                let dropped: Vec<&str> = dropped.iter().map(|c| c.label()).collect();
                format!(
                    "{agent} is created without {}: its function does not allow it.",
                    dropped.join(", ")
                )
            }
            MigrationNote::Invalid { agent, reason } => {
                format!("{agent} is skipped: it would not be a valid agent ({reason}).")
            }
            MigrationNote::NoRoom { agent } => {
                format!("{agent} is skipped: the gateway holds the most agents it may.")
            }
            MigrationNote::Kept { kind, id, why } => {
                let kind = match kind {
                    OldFileKind::Profile => "Profile",
                    OldFileKind::Team => "Team",
                };
                match why {
                    KeptBecause::AgentMissing => format!(
                        "{kind} {id} is kept: the agent it became no longer exists, so it is the only copy."
                    ),
                    KeptBecause::WorkItems { count } => format!(
                        "{kind} {id} is kept: {count} work items not yet started are assigned to it."
                    ),
                    KeptBecause::Team { team } => {
                        format!("{kind} {id} is kept: team {team} stays and reads it.")
                    }
                }
            }
            MigrationNote::TeamIncomplete { team, agent } => {
                format!(
                    "{agent} is skipped: another agent of team {team} is, and a team moves whole."
                )
            }
        };
        f.write_str(&words)
    }
}
