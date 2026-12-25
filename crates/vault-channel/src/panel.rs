//! What every client's vault page says and edits: credentials in words, and
//! the drafts of a credential's policy and access list. Nothing here is
//! secret and nothing here decides; the broker does.
use crate::{
    AccessPolicy, AgentEntry, AgentLevel, AgentList, CREDENTIALS_SCHEMA_VERSION, Code,
    CredentialKind, CredentialMeta, CredentialOrigin, CredentialPage, EntryDisabler, Failure,
    MAX_CREDENTIAL_PAGE, MAX_CREDENTIAL_PAGE_BYTES, MAX_POLICY_SCOPES,
};
use a206_core::{ErrorKind, ErrorReport};
use std::collections::{BTreeMap, BTreeSet};

/// A broker answered a request with a reply to another.
pub fn unexpected() -> Failure {
    Failure {
        code: Code::Other,
        report: ErrorReport::new(ErrorKind::Protocol, "unexpected vault setup reply"),
    }
}

pub fn kind_words(kind: CredentialKind) -> &'static str {
    match kind {
        CredentialKind::ApiKey => "API key",
        CredentialKind::HttpPasskey => "HTTP passkey",
        CredentialKind::UsernamePassword => "Login",
        CredentialKind::SshKey => "SSH key",
        CredentialKind::Token => "Token",
        CredentialKind::FormAutofill => "Form autofill",
        CredentialKind::PaymentMethod => "Payment method",
        CredentialKind::SecureNote => "Secure note",
        CredentialKind::Other => "Other",
    }
}

/// What a use of a credential with `policy` takes. Identifiers are quoted:
/// each is exact, blanks included.
pub fn policy_words(policy: &AccessPolicy) -> String {
    let draft = PolicyDraft::new(policy.clone());
    let listed = |scopes: &[String]| {
        let quoted: Vec<String> = scopes.iter().map(|scope| format!("{scope:?}")).collect();
        quoted.join(", ")
    };
    match policy {
        AccessPolicy::SkillOnly(scopes) if scopes.is_empty() => "Never: no skill is listed".into(),
        AccessPolicy::TriggerOnly(scopes) if scopes.is_empty() => {
            "Never: no trigger is listed".into()
        }
        AccessPolicy::SkillOnly(scopes) => format!("In skills {}", listed(scopes)),
        AccessPolicy::TriggerOnly(scopes) => format!("From triggers {}", listed(scopes)),
        _ => draft.kind.label().into(),
    }
}

/// Whether the credential can be the key for `origin`: an SSH key for an
/// `ssh://` server, an API key or token for any other.
pub fn is_key_for(meta: &CredentialMeta, origin: &str) -> bool {
    let kind = if origin.starts_with("ssh://") {
        matches!(meta.kind, CredentialKind::SshKey)
    } else {
        matches!(meta.kind, CredentialKind::ApiKey | CredentialKind::Token)
    };
    !meta.disabled && kind && meta.destinations.iter().any(|known| known == origin)
}

impl CredentialOrigin {
    /// Who owns the credential and which agent stored it, when an agent did
    /// either (AUTH-091, AUTH-100); `None` for the user's own entries.
    pub fn words(&self) -> Option<String> {
        let owner = self
            .owner
            .as_ref()
            .map(|agent| format!("Owned by agent {agent}"));
        let stored = self
            .stored_by
            .as_ref()
            .map(|agent| format!("Stored by agent {agent} from a value it obtained"));
        match (owner, stored) {
            (Some(owner), Some(stored)) => Some(format!("{owner}. {stored}.")),
            (Some(line), None) | (None, Some(line)) => Some(format!("{line}.")),
            (None, None) => None,
        }
    }
}

impl CredentialPage {
    /// Whether a client can show the page and ask for the one after it.
    pub fn valid(&self) -> bool {
        self.version == CREDENTIALS_SCHEMA_VERSION
            && self.entries.len() <= usize::from(MAX_CREDENTIAL_PAGE)
            && self.total >= self.entries.len()
            && rmp_serde::to_vec_named(self)
                .is_ok_and(|bytes| bytes.len() <= MAX_CREDENTIAL_PAGE_BYTES)
            && self.entries.windows(2).all(|pair| pair[0].0 < pair[1].0)
            && self
                .next
                .as_ref()
                .is_none_or(|next| self.entries.last().is_some_and(|(name, _)| name == next))
            && (self.origins.is_empty() || self.origins.len() == self.entries.len())
            && self.origins.iter().all(CredentialOrigin::valid)
    }
}

/// The rule of a policy, apart from the identifiers it lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyKind {
    Always,
    Approval,
    Auth,
    Skills,
    Triggers,
}
impl PolicyKind {
    pub const ALL: [Self; 5] = [
        Self::Always,
        Self::Approval,
        Self::Auth,
        Self::Skills,
        Self::Triggers,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Always => "Without asking",
            Self::Approval => "Ask me each time",
            Self::Auth => "Ask for the vault password or code",
            Self::Skills => "Only in listed skills",
            Self::Triggers => "Only from listed triggers",
        }
    }
}

/// A policy being changed. Each rule keeps its own identifiers, so choosing
/// another and coming back loses none.
#[derive(Clone, Debug, PartialEq)]
pub struct PolicyDraft {
    pub kind: PolicyKind,
    skills: Vec<String>,
    triggers: Vec<String>,
}
impl PolicyDraft {
    pub fn new(policy: AccessPolicy) -> Self {
        let (kind, skills, triggers) = match policy {
            AccessPolicy::Always => (PolicyKind::Always, vec![], vec![]),
            AccessPolicy::WithApproval => (PolicyKind::Approval, vec![], vec![]),
            AccessPolicy::WithAuth => (PolicyKind::Auth, vec![], vec![]),
            AccessPolicy::SkillOnly(scopes) => (PolicyKind::Skills, scopes, vec![]),
            AccessPolicy::TriggerOnly(scopes) => (PolicyKind::Triggers, vec![], scopes),
        };
        Self {
            kind,
            skills,
            triggers,
        }
    }
    pub fn policy(&self) -> AccessPolicy {
        match self.kind {
            PolicyKind::Always => AccessPolicy::Always,
            PolicyKind::Approval => AccessPolicy::WithApproval,
            PolicyKind::Auth => AccessPolicy::WithAuth,
            PolicyKind::Skills => AccessPolicy::SkillOnly(self.skills.clone()),
            PolicyKind::Triggers => AccessPolicy::TriggerOnly(self.triggers.clone()),
        }
    }
    /// The identifiers its rule lists; `None` for a rule that lists none.
    pub fn scopes(&self) -> Option<&Vec<String>> {
        match self.kind {
            PolicyKind::Skills => Some(&self.skills),
            PolicyKind::Triggers => Some(&self.triggers),
            _ => None,
        }
    }
    pub fn scopes_mut(&mut self) -> Option<&mut Vec<String>> {
        match self.kind {
            PolicyKind::Skills => Some(&mut self.skills),
            PolicyKind::Triggers => Some(&mut self.triggers),
            _ => None,
        }
    }
    /// It lists more than a client may edit; the vault's own command can.
    pub fn is_oversized(&self) -> bool {
        self.scopes()
            .is_some_and(|scopes| scopes.len() > MAX_POLICY_SCOPES)
    }
}

pub const LEVELS: [AgentLevel; 3] = [AgentLevel::Use, AgentLevel::Lease, AgentLevel::Lend];

pub fn level_words(level: AgentLevel) -> &'static str {
    match level {
        AgentLevel::Use => "Use",
        AgentLevel::Lease => "Lease only",
        AgentLevel::Lend => "Use and lend",
    }
}

/// Whether an entry is on, and who turned it off.
pub fn entry_words(entry: &AgentEntry) -> String {
    match &entry.disabled {
        None => "Enabled".to_owned(),
        Some(EntryDisabler::User) => "Turned off by you".to_owned(),
        Some(EntryDisabler::Manager { agent, reason }) => {
            format!("Turned off by its manager {agent}: {reason}")
        }
    }
}

/// One line for each change that makes `read` into `agents`.
pub fn list_changes(read: &AgentList, agents: &AgentList) -> Vec<String> {
    let mut lines = vec![];
    for (agent, entry) in agents {
        match read.get(agent) {
            None => lines.push(format!("Add {agent} ({})", level_words(entry.level))),
            Some(was) if was.level != entry.level => lines.push(format!(
                "{agent}: {} instead of {}",
                level_words(entry.level),
                level_words(was.level)
            )),
            Some(_) => {}
        }
        if let Some(was) = read.get(agent)
            && was.disabled != entry.disabled
        {
            lines.push(match (&was.disabled, &entry.disabled) {
                (None, Some(_)) => format!("Turn off {agent}"),
                (Some(_), None) => format!("Turn on {agent}"),
                // Who turned it off decides who may turn it on (AUTH-098).
                _ => format!(
                    "{agent}: {} instead of {}",
                    entry_words(entry),
                    entry_words(was)
                ),
            });
        }
    }
    for agent in read.keys().filter(|agent| !agents.contains_key(*agent)) {
        lines.push(format!("Remove {agent}"));
    }
    lines
}

/// A credential's access list as read, and the user's changes to it.
#[derive(Clone, Debug, PartialEq)]
pub struct ListDraft {
    /// Which credential of the name was read, so that saving never changes
    /// another that took its place.
    pub incarnation: Option<String>,
    pub read: AgentList,
    pub agents: AgentList,
    /// Who had turned off the entries that were off when read. One removed
    /// since is no longer here: added again, it starts afresh.
    kept: BTreeMap<String, EntryDisabler>,
}
impl ListDraft {
    pub fn new(incarnation: Option<String>, agents: AgentList) -> Self {
        let kept = agents
            .iter()
            .filter_map(|(agent, entry)| Some((agent.clone(), entry.disabled.clone()?)))
            .collect();
        Self {
            incarnation,
            read: agents.clone(),
            agents,
            kept,
        }
    }
    /// Turn `agent`'s entry on, or off. An entry off when read and turned
    /// back off keeps whoever turned it off, so a manager may still turn on
    /// what it paused (AUTH-098); any other is turned off by the user.
    pub fn switch(&mut self, agent: &str) {
        let was = self.kept.get(agent).cloned();
        if let Some(entry) = self.agents.get_mut(agent) {
            entry.disabled = match entry.disabled {
                Some(_) => None,
                None => Some(was.unwrap_or(EntryDisabler::User)),
            };
        }
    }
    pub fn set_level(&mut self, agent: &str, level: AgentLevel) {
        if let Some(entry) = self.agents.get_mut(agent) {
            entry.level = level;
        }
    }
    pub fn remove(&mut self, agent: &str) {
        self.agents.remove(agent);
        self.kept.remove(agent);
    }
    /// Add `agents` at `level`, enabled. One already listed keeps its entry.
    pub fn add(&mut self, agents: BTreeSet<String>, level: AgentLevel) {
        for agent in agents {
            self.agents.entry(agent).or_insert(AgentEntry {
                level,
                disabled: None,
            });
        }
    }
    pub fn is_changed(&self) -> bool {
        self.agents != self.read
    }
}

#[cfg(test)]
mod tests;
