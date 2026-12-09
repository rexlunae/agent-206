//! What the credential tools (`crate::credential_tool`) do through the
//! gateway: lend a credential for the ticket the lending agent works on,
//! list the leases an agent gave or received, and revoke one it gave
//! (AUTH-085, AUTH-088, AUTH-090). The broker checks every term against the
//! vault; the gateway names the lender and the ticket, and makes sure a
//! lease never outlives its ticket's closure.
use super::{Gateway, GatewayError, Result, check};
use a206_core::{Id, tickets::Party};

/// The gateway, as the credential tools reach it.
#[derive(Clone)]
pub struct Lending {
    /// The gateway without its tool hosts, so holding it forms no cycle.
    base: Gateway,
}
impl Gateway {
    pub fn lending(&self) -> Lending {
        let mut base = self.clone();
        base.tool_hosts = Default::default();
        base.delegation = Default::default();
        Lending { base }
    }
}

/// What a lender asks for, before the gateway names the ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LendTerms {
    pub credential: String,
    pub recipient: String,
    pub destinations: Vec<String>,
    /// From now; at most [`a206_vault::MAX_LEASE_SECS`].
    pub lasts_secs: u64,
    pub max_uses: Option<u32>,
    pub business_case: String,
}

impl Lending {
    /// Whether the user has a vault to lend from.
    pub fn has_vault(&self) -> bool {
        self.base
            .lock()
            .is_ok_and(|store| a206_broker::vault_path(&store.root).exists())
    }

    fn broker(&self) -> Result<(std::path::PathBuf, Option<a206_core::BrokerPairing>)> {
        let root = self.base.lock()?.root.clone();
        check(
            a206_broker::vault_path(&root).exists(),
            GatewayError::NotFound("the user has no vault to lend credentials from"),
        )?;
        Ok((root, self.base.pairing()?))
    }

    /// Whether `ticket` is open and assigned to `agent`.
    fn works_on(&self, agent: &str, ticket: Id) -> Result<bool> {
        let store = self.base.lock()?;
        Ok(store.ticket(ticket)?.is_some_and(|stored| {
            stored.ticket.status.is_open()
                && stored.ticket.assignee == Party::Agent(agent.to_owned())
        }))
    }

    /// `lender` lends a credential for `ticket`, the open ticket it works
    /// in the calling conversation. Lending after the ticket closed is
    /// refused; a lease the broker made while it was closing is ended at
    /// once, and if that fails the closure stops vouching that its leases
    /// ended, so the ticket cannot reopen with the lease live.
    pub async fn lend(
        &self,
        lender: &str,
        ticket: Option<Id>,
        terms: LendTerms,
    ) -> Result<a206_vault::Lease> {
        let ticket = ticket.ok_or(GatewayError::Denied(
            "a credential is lent for one ticket, and this conversation works on no open ticket",
        ))?;
        check(
            terms.lasts_secs > 0 && terms.lasts_secs <= a206_vault::MAX_LEASE_SECS,
            GatewayError::Invalid("a lease lasts from 1 second to 7 days"),
        )?;
        check(
            self.works_on(lender, ticket)?,
            GatewayError::Denied("the ticket this conversation works on is closed or reassigned"),
        )?;
        // Recipients are agents of this gateway (AUTH-085, AUTH-087).
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let recipient = terms.recipient.clone();
        let known =
            tokio::task::spawn_blocking(move || crate::agents::find(&agents, &recipient).is_ok())
                .await?;
        check(
            known,
            GatewayError::NotFound("recipient: no agent of this gateway has that ID"),
        )?;
        let (root, pairing) = self.broker()?;
        let terms = a206_vault::LeaseTerms {
            credential: terms.credential,
            recipient: terms.recipient,
            ticket,
            destinations: terms.destinations,
            expires_at: crate::provider::now().saturating_add(terms.lasts_secs),
            max_uses: terms.max_uses,
            business_case: terms.business_case,
        };
        let lease =
            crate::provider::lend(&root, pairing.as_ref(), lender.to_owned(), terms).await?;
        // A close written before this check ended the ticket's leases
        // before this one existed; one written after it ends this one too.
        let closed = {
            let store = self.base.lock()?;
            !store
                .ticket(ticket)?
                .is_some_and(|stored| stored.ticket.status.is_open())
        };
        if closed {
            match crate::provider::end_ticket_leases(&root, pairing.as_ref(), ticket).await {
                Ok(()) => {}
                Err(error) => {
                    crate::error::handle("end_ticket_leases", &error);
                    self.base.lock()?.unconfirm_ticket_closure(ticket)?;
                }
            }
            return Err(GatewayError::Conflict(
                "the ticket closed while the credential was being lent, so the lease ended",
            ));
        }
        Ok(lease)
    }

    /// The leases `agent` gave or received.
    pub async fn leases(&self, agent: &str) -> Result<Vec<a206_vault::Lease>> {
        let (root, pairing) = self.broker()?;
        Ok(crate::provider::agent_leases(&root, pairing.as_ref(), agent.to_owned()).await?)
    }

    /// `lender` revokes lease `id`, which it gave (AUTH-088).
    pub async fn revoke(&self, lender: &str, id: Id) -> Result<()> {
        let (root, pairing) = self.broker()?;
        Ok(crate::provider::revoke_lease(&root, pairing.as_ref(), lender.to_owned(), id).await?)
    }
}
