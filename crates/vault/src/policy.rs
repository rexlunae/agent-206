//! Compatibility reexports; the shared definitions have no vault values or I/O.
pub use a206_vault_types::{
    AccessContext, AccessPolicy, AgentCredential, AgentEntry, AgentLevel, AgentList, Alphabet,
    CredentialKind, CredentialMeta, Denial, EntryDisabler, Generated, HeldLease, KEEP_ENDED_SECS,
    Lease, LeaseEnd, LeaseRefusal, LeaseState, LeaseTerms, MAX_AGENT_CREDENTIALS, MAX_AGENT_ID,
    MAX_BUSINESS_CASE, MAX_DISABLE_REASON, MAX_GENERATED_LENGTH, MAX_LEASE_SECS, MAX_LEASES,
    MAX_OWNED_CREDENTIALS, MAX_OWNED_LABEL, MAX_STORED_VALUE, MIN_GENERATED_LENGTH, OwnedChange,
    SwitchOutcome, Switched, agent_may_use, end_where, switch_entry, valid_agent_id,
    valid_agent_list, valid_reason,
};
