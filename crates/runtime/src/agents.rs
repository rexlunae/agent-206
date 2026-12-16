//! Reads and writes the user's agents (`a206_core::agents`) in the gateway
//! profile's `agents` directory (AGT-001–AGT-005), under the same rules as
//! agent profiles (`crate::agent_profiles`): bounded regular files in
//! protected gateway state, written atomically behind a digest guard, each
//! unusable file reported beside the agents that can be used.
use crate::agent_profiles::{self, ProfileError, Source};
use a206_core::{
    Agent, AgentDraft, AgentModel, AgentSummary, Agents, Capability, ErrorKind, Function,
    ToolPermission,
    agents::{
        MAX_ACCEPTS_FROM, MAX_ACTIVE, MAX_AGENTS, MAX_AVATAR, MAX_EFFORT, MAX_FILE,
        MAX_HELPER_MODELS, MAX_INSTRUCTIONS, MAX_LISTED_NAME, MAX_NAME, MAX_PERSONALITY,
        MAX_REVIEWERS, MAX_ROLE, MAX_ROUTES, MAX_SKILLS, MAX_STAFFED_TOOLS,
    },
    profiles::valid_id,
    providers::MAX_MODEL_ID,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Why agents, or one agent, could not be read or saved.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    File(#[from] ProfileError),
    #[error("the agent file is not valid agent TOML")]
    Parse(#[source] toml::de::Error),
    #[error("could not encode the agent TOML")]
    Encode(#[source] toml::ser::Error),
    #[error("`name` must be 1–{MAX_NAME} bytes")]
    Name,
    #[error("`role` must be 1–{MAX_ROLE} bytes")]
    Role,
    #[error("`personality` is limited to {MAX_PERSONALITY} bytes")]
    Personality,
    #[error("`instructions` are limited to {MAX_INSTRUCTIONS} bytes")]
    Instructions,
    #[error("`{field}` lists at most {limit}")]
    TooMany { field: &'static str, limit: usize },
    #[error("`{field}` lists `{name}` more than once")]
    Duplicate { field: &'static str, name: String },
    #[error("`{field}` names `{name}`, which is not an agent ID")]
    AgentId { field: &'static str, name: String },
    #[error("`{field}` names must be 1–{MAX_LISTED_NAME} bytes")]
    ListedName { field: &'static str },
    #[error("an agent cannot route to or review itself")]
    Itself,
    #[error(
        "a model needs a name of at most {MAX_MODEL_ID} bytes, and `connection` (at most {MAX_LISTED_NAME} bytes) names which connection lists it"
    )]
    Model,
    #[error("`effort` needs a `model` and is at most {MAX_EFFORT} bytes")]
    Effort,
    #[error("`max_active` must be 1–{MAX_ACTIVE}")]
    MaxActive,
    #[error("`avatar` must be 1–{MAX_AVATAR} bytes")]
    Avatar,
    #[error("`capabilities` names {0:?}, which the agent's function never allows")]
    AboveCeiling(Capability),
    #[error(
        "`everywhere` names {0:?}, which acts on one project: grant it on the agent's staffing there"
    )]
    TowardProject(Capability),
    #[error("`everywhere` names {0:?}, which the agent's `capabilities` do not allow")]
    AboveOwn(Capability),
    #[error(
        "`tools` sets at most {MAX_STAFFED_TOOLS} tools, each named by 1–64 ASCII letters, digits, `_` or `-`"
    )]
    Tools,
    #[error("no agent is named `{0}`")]
    Unknown(String),
    #[error("agent `{0}` could not be read")]
    Unusable(String, #[source] Box<AgentError>),
}
impl crate::error::Classified for AgentError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::File(error) => return crate::error::Classified::kind(error),
            Self::Encode(_) => ErrorKind::Internal,
            Self::Unknown(_) => ErrorKind::NotFound,
            Self::Parse(_)
            | Self::Name
            | Self::Role
            | Self::Personality
            | Self::Instructions
            | Self::TooMany { .. }
            | Self::Duplicate { .. }
            | Self::AgentId { .. }
            | Self::ListedName { .. }
            | Self::Itself
            | Self::Model
            | Self::Effort
            | Self::MaxActive
            | Self::Avatar
            | Self::AboveCeiling(_)
            | Self::TowardProject(_)
            | Self::Tools
            | Self::AboveOwn(_)
            | Self::Unusable(..) => ErrorKind::InvalidRequest,
        })
    }
}

fn one() -> u8 {
    1
}
fn is_one(n: &u8) -> bool {
    *n == 1
}

/// A helper model as the user writes it; unknown keys are refused.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FileModel {
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection: Option<String>,
}

/// An agent file's fields, as the user writes them (AGT-002). Unknown keys
/// are refused rather than ignored.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    personality: Option<String>,
    function: Function,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    helper_models: Vec<FileModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capabilities: Option<BTreeSet<Capability>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    everywhere: BTreeSet<Capability>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tools: BTreeMap<String, ToolPermission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    routes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reviewers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skills: Vec<String>,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    max_active: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    accepts_from: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    disabled: bool,
}

/// Every agent in `dir`, by ID, with the files that could not be used. A
/// missing directory holds no agents.
pub fn load(dir: &Path) -> Result<Agents, AgentError> {
    let (agents, problems) = agent_profiles::load_dir(
        dir,
        MAX_FILE,
        MAX_AGENTS,
        "Additional agent files",
        |source| parse(source).map(|agent| AgentSummary::from(&agent)),
    )?;
    Ok(Agents { agents, problems })
}

/// The agent named `id` in `dir`.
pub fn find(dir: &Path, id: &str) -> Result<Agent, AgentError> {
    match agent_profiles::source(dir, id, MAX_FILE) {
        Ok(None) => return Err(AgentError::Unknown(id.into())),
        Ok(Some(source)) => parse(source),
        Err(error) => Err(error.into()),
    }
    .map_err(|error| AgentError::Unusable(id.into(), Box::new(error)))
}

/// Validate and atomically create or update one agent. An update must name
/// the digest of the version the user opened; a create refuses to replace
/// an existing file (AGT-005).
pub fn save(
    dir: &Path,
    draft: AgentDraft,
    expected_digest: Option<&str>,
) -> Result<Agent, AgentError> {
    let id = draft.id.clone();
    let (agent, text) = checked(draft)?;
    agent_profiles::write_file(
        dir,
        &id,
        text.as_bytes(),
        expected_digest,
        MAX_FILE,
        MAX_AGENTS,
    )?;
    Ok(agent)
}

/// `draft` as the agent `save` would write, and its file text, checked
/// without writing anything.
pub fn checked(draft: AgentDraft) -> Result<(Agent, String), AgentError> {
    let id = draft.id.clone();
    let text = to_toml(draft)?;
    let digest = crate::instructions::hex(&Sha256::digest(text.as_bytes()));
    let agent = parse(Source {
        id,
        text: text.clone(),
        digest,
    })?;
    Ok((agent, text))
}

/// The agent file text for `draft`, as the gateway writes it: what
/// `agent206 agents show` prints and `create`/`edit` read back.
pub fn to_toml(draft: AgentDraft) -> Result<String, AgentError> {
    let (model, connection) = match draft.model {
        Some(m) => (Some(m.model), m.connection),
        None => (None, None),
    };
    let file = File {
        name: draft.name,
        role: draft.role,
        personality: draft.personality,
        function: draft.function,
        instructions: draft.instructions,
        model,
        connection,
        effort: draft.effort,
        helper_models: draft
            .helper_models
            .into_iter()
            .map(|m| FileModel {
                model: m.model,
                connection: m.connection,
            })
            .collect(),
        capabilities: draft.capabilities,
        everywhere: draft.everywhere,
        tools: draft.tool_permissions,
        routes: draft.routes,
        reviewers: draft.reviewers,
        skills: draft.skills,
        max_active: draft.max_active,
        accepts_from: draft.accepts_from,
        avatar: draft.avatar,
        disabled: draft.disabled,
    };
    toml::to_string(&file).map_err(AgentError::Encode)
}

/// The agent `id` defined by agent file `text`, checked as the gateway
/// checks a file it reads (AGT-002), so a client can refuse a bad edit
/// before sending it.
pub fn from_toml(id: &str, text: &str) -> Result<AgentDraft, AgentError> {
    parse(Source {
        id: id.into(),
        text: text.into(),
        digest: String::new(),
    })
    .map(|agent| agent.definition)
}

/// The marker left beside a deleted agent's file: `<id>.retired`.
const RETIRED: &str = "retired";

/// Delete agent `id`, only when its file is still the version the user
/// reviewed. The id is marked retired first, so an agent created later with
/// it is checked against the vault before it starts ([`retired`]).
pub fn delete(dir: &Path, id: &str, expected_digest: &str) -> Result<(), AgentError> {
    match agent_profiles::source(dir, id, MAX_FILE)? {
        Some(source) if source.digest == expected_digest => {}
        _ => return Err(ProfileError::Conflict.into()),
    }
    let token = uuid::Uuid::new_v4().to_string();
    agent_profiles::set_mark(dir, id, RETIRED, Some(&token))?;
    Ok(agent_profiles::remove_file(
        dir,
        id,
        expected_digest,
        MAX_FILE,
    )?)
}

/// If an agent with id `id` was deleted and no agent has been created with
/// it since, the token of that deletion: each deletion writes a new one, so
/// a check made against one deletion is not taken for a later one. The
/// vault may still name a deleted agent: the user's access lists and leases
/// are the user's to change, so deleting an agent does not touch them.
pub fn retired(dir: &Path, id: &str) -> Result<Option<String>, AgentError> {
    Ok(agent_profiles::mark(dir, id, RETIRED)?)
}

/// Clear `id`'s retired mark, once an agent has been created with it.
pub fn unretire(dir: &Path, id: &str) -> Result<(), AgentError> {
    Ok(agent_profiles::set_mark(dir, id, RETIRED, None)?)
}

/// `names` checked as `field`: at most `limit`, none repeated, each passing
/// `valid`.
fn list(
    field: &'static str,
    names: Vec<String>,
    limit: usize,
    valid: impl Fn(&str) -> Result<(), AgentError>,
) -> Result<Vec<String>, AgentError> {
    if names.len() > limit {
        return Err(AgentError::TooMany { field, limit });
    }
    let mut seen = BTreeSet::new();
    for name in &names {
        valid(name)?;
        if !seen.insert(name.as_str()) {
            return Err(AgentError::Duplicate {
                field,
                name: name.clone(),
            });
        }
    }
    Ok(names)
}

/// A model by its name, at most the catalog's [`MAX_MODEL_ID`] bytes, and
/// its connection label, at most [`MAX_LISTED_NAME`].
fn model_named(model: String, connection: Option<String>) -> Result<AgentModel, AgentError> {
    if model.len() > MAX_MODEL_ID
        || connection
            .as_deref()
            .is_some_and(|c| c.len() > MAX_LISTED_NAME)
    {
        return Err(AgentError::Model);
    }
    Ok(AgentModel { model, connection })
}

fn trimmed(text: Option<String>) -> Option<String> {
    text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
}

/// An agent from its file.
pub(crate) fn parse(source: Source) -> Result<Agent, AgentError> {
    if !valid_id(&source.id) {
        return Err(ProfileError::Id.into());
    }
    let file: File = toml::from_str(&source.text).map_err(AgentError::Parse)?;
    let name = file.name.trim();
    if name.is_empty() || name.len() > MAX_NAME {
        return Err(AgentError::Name);
    }
    let role = file.role.trim();
    if role.is_empty() || role.len() > MAX_ROLE {
        return Err(AgentError::Role);
    }
    let personality = trimmed(file.personality);
    if personality
        .as_ref()
        .is_some_and(|p| p.len() > MAX_PERSONALITY)
    {
        return Err(AgentError::Personality);
    }
    if file.instructions.len() > MAX_INSTRUCTIONS {
        return Err(AgentError::Instructions);
    }
    let model = match (trimmed(file.model), trimmed(file.connection)) {
        (Some(model), connection) => Some(model_named(model, connection)?),
        (None, None) => None,
        (None, Some(_)) => return Err(AgentError::Model),
    };
    // An effort belongs to the model it is for; whether that model offers it
    // is checked when a conversation starts, against its API's listing.
    let effort = trimmed(file.effort);
    if effort
        .as_deref()
        .is_some_and(|e| model.is_none() || e.len() > MAX_EFFORT || e.chars().any(char::is_control))
    {
        return Err(AgentError::Effort);
    }
    if file.helper_models.len() > MAX_HELPER_MODELS {
        return Err(AgentError::TooMany {
            field: "helper_models",
            limit: MAX_HELPER_MODELS,
        });
    }
    let mut helper_models = Vec::with_capacity(file.helper_models.len());
    for m in file.helper_models {
        let model = trimmed(Some(m.model)).ok_or(AgentError::Model)?;
        let entry = model_named(model, trimmed(m.connection))?;
        if helper_models.contains(&entry) {
            return Err(AgentError::Duplicate {
                field: "helper_models",
                name: entry.model,
            });
        }
        helper_models.push(entry);
    }
    if let Some(own) = &file.capabilities {
        let ceiling = file.function.ceiling();
        if let Some(above) = own.iter().find(|c| !ceiling.contains(c)) {
            return Err(AgentError::AboveCeiling(*above));
        }
    }
    if file.tools.len() > MAX_STAFFED_TOOLS
        || !file.tools.keys().all(|t| crate::tools::valid_name(t))
    {
        return Err(AgentError::Tools);
    }
    if let Some(project) = file.everywhere.iter().find(|c| c.toward_project()) {
        return Err(AgentError::TowardProject(*project));
    }
    let ceiling = file.function.ceiling();
    if let Some(above) = file.everywhere.iter().find(|c| !ceiling.contains(c)) {
        return Err(AgentError::AboveCeiling(*above));
    }
    if let Some(own) = &file.capabilities
        && let Some(above) = file.everywhere.iter().find(|c| !own.contains(c))
    {
        return Err(AgentError::AboveOwn(*above));
    }
    let agent_id = |field| {
        let id = source.id.clone();
        move |name: &str| {
            if !valid_id(name) {
                Err(AgentError::AgentId {
                    field,
                    name: name.into(),
                })
            } else if name == id {
                Err(AgentError::Itself)
            } else {
                Ok(())
            }
        }
    };
    let listed = |field| {
        move |name: &str| {
            if name.trim().is_empty() || name.len() > MAX_LISTED_NAME {
                Err(AgentError::ListedName { field })
            } else {
                Ok(())
            }
        }
    };
    let routes = list("routes", file.routes, MAX_ROUTES, agent_id("routes"))?;
    let reviewers = list(
        "reviewers",
        file.reviewers,
        MAX_REVIEWERS,
        agent_id("reviewers"),
    )?;
    let skills = list("skills", file.skills, MAX_SKILLS, listed("skills"))?;
    let accepts_from = list(
        "accepts_from",
        file.accepts_from,
        MAX_ACCEPTS_FROM,
        listed("accepts_from"),
    )?;
    if !(1..=MAX_ACTIVE).contains(&file.max_active) {
        return Err(AgentError::MaxActive);
    }
    let avatar = trimmed(file.avatar);
    if avatar.as_ref().is_some_and(|a| a.len() > MAX_AVATAR) {
        return Err(AgentError::Avatar);
    }
    Ok(Agent {
        definition: AgentDraft {
            id: source.id,
            name: name.into(),
            role: role.into(),
            personality,
            function: file.function,
            instructions: file.instructions.trim().to_owned(),
            model,
            effort,
            helper_models,
            capabilities: file.capabilities,
            everywhere: file.everywhere,
            // A setting saved under a tool's old name applies under its new
            // one (RUN-054), so a saved Deny keeps denying.
            tool_permissions: {
                let mut tools = file.tools;
                a206_core::tools::rename_tools(&mut tools);
                tools
            },
            routes,
            reviewers,
            skills,
            max_active: file.max_active,
            accepts_from,
            avatar,
            disabled: file.disabled,
        },
        digest: source.digest,
    })
}

#[cfg(test)]
mod tests;
