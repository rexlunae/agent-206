//! Credential leases kept in the encrypted vault (AUTH-085 – AUTH-089). The
//! rules live in `a206_vault_types`; this module stores the leases under a
//! reserved key and applies those rules to the vault's own state.
use uuid::Uuid;

use crate::{Error, Lease, LeaseEnd, LeaseTerms, Vault};

/// Every lease, live and recently ended, as one JSON list: a reserved key,
/// so no raw read or write can reach it.
pub(crate) const LEASES_KEY: &str = "__a206_leases";

impl Vault {
    /// Every lease the vault holds, live, pending and recently ended.
    pub fn leases(&self) -> Result<Vec<Lease>, Error> {
        match self.raw(LEASES_KEY)? {
            None => Ok(Vec::new()),
            Some(json) => json
                .expose(|j| serde_json::from_str(j))
                .map_err(|_| Error::Corrupted),
        }
    }

    /// The leases to show at `now`: those ended more than
    /// [`a206_vault_types::KEEP_ENDED_SECS`] ago are left out, as the next
    /// write forgets them.
    pub fn listed_leases(&self, now: u64) -> Result<Vec<Lease>, Error> {
        let mut leases = self.leases()?;
        a206_vault_types::forget_old(&mut leases, now);
        Ok(leases)
    }

    pub(crate) fn store_leases(&mut self, leases: &[Lease]) -> Result<(), Error> {
        let json = leases_json(leases)?;
        self.commit(|inner| write_leases(inner, json.as_deref()))
    }

    /// `lender` lends a credential on `terms` as lease `id` (AUTH-085,
    /// AUTH-086). Agent access must be on and the credential enabled, as for
    /// any agent use.
    pub fn lend(
        &mut self,
        lender: &str,
        terms: LeaseTerms,
        id: Uuid,
        now: u64,
    ) -> Result<Lease, Error> {
        if !self.agent_access()? {
            return Err(crate::Denial::AgentAccessDisabled.into());
        }
        let meta = self.credential(&terms.credential)?;
        if meta.disabled {
            return Err(crate::Denial::Disabled.into());
        }
        let list = self.agent_list(&terms.credential)?;
        let mut leases = self.leases()?;
        let lease = a206_vault_types::lend(
            &mut leases,
            &list,
            &meta.destinations,
            lender,
            terms,
            id,
            now,
        )?;
        self.store_leases(&leases)?;
        Ok(lease)
    }

    /// The user approves or refuses a pending lease (AUTH-086).
    pub fn decide_lease(&mut self, id: Uuid, approve: bool, now: u64) -> Result<Lease, Error> {
        let mut leases = self.leases()?;
        a206_vault_types::decide(&mut leases, id, approve, now)?;
        self.store_leases(&leases)?;
        Ok(found(&leases, id))
    }

    /// Revoke a lease: the user's (`lender` None) or the lender's own
    /// (AUTH-088).
    pub fn revoke_lease(
        &mut self,
        id: Uuid,
        lender: Option<&str>,
        now: u64,
    ) -> Result<Lease, Error> {
        let mut leases = self.leases()?;
        a206_vault_types::revoke(&mut leases, id, lender, now)?;
        self.store_leases(&leases)?;
        Ok(found(&leases, id))
    }

    /// End every open lease for `ticket`, because it closed (AUTH-085).
    /// Returns the leases it ended.
    pub fn end_ticket_leases(&mut self, ticket: Uuid, now: u64) -> Result<Vec<Lease>, Error> {
        self.end_leases(LeaseEnd::TicketClosed, now, |l| l.terms.ticket == ticket)
    }

    /// End lease `id` if it was made and is still open, because the
    /// gateway withdrew the lend that asked for it. Returns the lease it
    /// ended, if any.
    pub fn withdraw_lease(&mut self, id: Uuid, now: u64) -> Result<Vec<Lease>, Error> {
        self.end_leases(LeaseEnd::Withdrawn, now, |l| l.id == id)
    }

    pub(crate) fn end_leases(
        &mut self,
        why: LeaseEnd,
        now: u64,
        matches: impl Fn(&Lease) -> bool,
    ) -> Result<Vec<Lease>, Error> {
        let mut leases = self.leases()?;
        let ended = a206_vault_types::end_where(&mut leases, why, now, matches);
        if !ended.is_empty() {
            self.store_leases(&leases)?;
        }
        Ok(ended)
    }

    /// Whether `agent` may have the broker use credential `name` at
    /// `destination` for `ticket` (AUTH-081): agent access is on, the
    /// credential is enabled, and the agent is listed `use` or `lend` with
    /// its entry enabled or holds a live lease for that ticket and
    /// destination, and the credential's policy passes. A leased use is
    /// counted against the lease, which is returned so the use can be
    /// recorded with it (AUTH-089). The destination binding check follows.
    pub fn check_agent_use(
        &mut self,
        name: &str,
        agent: &str,
        ticket: Option<Uuid>,
        destination: &str,
        now: u64,
    ) -> Result<Option<Lease>, Error> {
        if !self.agent_access()? {
            return Err(crate::Denial::AgentAccessDisabled.into());
        }
        let meta = self.credential(name)?;
        if meta.disabled {
            return Err(crate::Denial::Disabled.into());
        }
        let list = self.agent_list(name)?;
        let mut leases = self.leases()?;
        let leased =
            a206_vault_types::may_use(&list, &leases, name, agent, ticket, destination, now)?;
        // The credential's own policy applies to listed and leased uses
        // alike; no approval or authentication travels with an agent's use
        // yet, so only `Always` passes.
        meta.authorize(true, &crate::AccessContext::default())?;
        let Some(index) = leased else {
            return Ok(None);
        };
        // A use the binding check would refuse must not spend the lease.
        if !meta.destinations.iter().any(|d| d == destination) {
            return Err(crate::Denial::DestinationNotBound.into());
        }
        leases[index].count_use(now);
        let lease = leases[index].clone();
        self.store_leases(&leases)?;
        Ok(Some(lease))
    }
}

/// The stored form of `leases`; None when there are none, so the key goes.
pub(crate) fn leases_json(leases: &[Lease]) -> Result<Option<zeroize::Zeroizing<String>>, Error> {
    if leases.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(leases)
        .map(|j| Some(zeroize::Zeroizing::new(j)))
        .map_err(|_| Error::Corrupted)
}

/// Inside a commit: store what [`leases_json`] made.
pub(crate) fn write_leases(inner: &mut securestore::SecretsManager, json: Option<&String>) {
    match json {
        Some(json) => inner.set(LEASES_KEY, json.as_str()),
        None => crate::forget(inner, LEASES_KEY),
    }
}

fn found(leases: &[Lease], id: Uuid) -> Lease {
    // Invariant: the rule that just changed lease `id` found it in `leases`.
    leases
        .iter()
        .find(|l| l.id == id)
        .cloned()
        .expect("the changed lease is in the list")
}
