//! Compatibility reexports; the shared definitions have no vault values or I/O.
pub use a206_vault_types::{
    AccessContext, AccessPolicy, AgentEntry, AgentLevel, AgentList, CredentialKind, CredentialMeta,
    Denial, EntryDisabler, agent_may_use, valid_agent_id, valid_agent_list,
};
