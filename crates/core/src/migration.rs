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
