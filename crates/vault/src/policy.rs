//! Compatibility reexports; the shared definitions have no vault values or I/O.
pub use a206_vault_types::{
    AccessContext, AccessPolicy, AgentCredential, AgentEntry, AgentLevel, AgentList,
    CredentialKind, CredentialMeta, Denial, EntryDisabler, HeldLease, KEEP_ENDED_SECS, Lease,
    LeaseEnd, LeaseRefusal, LeaseState, LeaseTerms, MAX_AGENT_CREDENTIALS, MAX_BUSINESS_CASE,
    MAX_LEASE_SECS, MAX_LEASES, agent_may_use, end_where, valid_agent_id, valid_agent_list,
};
