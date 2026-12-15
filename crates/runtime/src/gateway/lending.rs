//! What the credential tools (`crate::credential_tool`) do through the
//! gateway: lend a credential for the ticket the lending agent works on,
//! list the leases an agent gave or received, and revoke one it gave
//! (AUTH-085, AUTH-088, AUTH-090). The broker checks every term against the
//! vault; the gateway names the lender and the ticket, and makes sure a
//! lease never outlives its ticket's closure.
use super::{Gateway, GatewayError, Result, check, poisoned};
use a206_core::{Id, tickets::Party};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

/// Lends whose outcome the gateway does not know, by ticket.
pub(super) type InFlight = Arc<Mutex<Lends>>;

#[derive(Debug, Default)]
pub(super) struct Lends {
    /// Lends sent, or about to be sent, to the broker and not yet answered.
    running: BTreeMap<Id, usize>,
    /// Lends whose broker call failed without an answer, and whose
    /// withdrawal failed too, by ticket and lease ID: the broker may have
    /// made the lease anyway, or may still make it, so each is withdrawn
    /// when the ticket's leases end, before it can reopen.
    uncertain: BTreeMap<Id, BTreeSet<Id>>,
    /// Closes and reopens ending a ticket's leases, from the write (or the
    /// check before it) until the broker answered: none overlaps another,
    /// and no lend starts meanwhile, so a late cleanup never ends a lease
    /// made after it.
    cleaning: BTreeMap<Id, usize>,
}
impl Lends {
    fn count(map: &mut BTreeMap<Id, usize>, ticket: Id) {
        *map.entry(ticket).or_default() += 1;
    }
    fn uncount(map: &mut BTreeMap<Id, usize>, ticket: Id) {
        if let Some(count) = map.get_mut(&ticket) {
            *count -= 1;
            if *count == 0 {
                map.remove(&ticket);
            }
        }
    }
}

/// A close or reopen ending a ticket's leases, until it is dropped.
pub(super) struct CleanupGuard {
    lends: InFlight,
    ticket: Id,
}
impl Drop for CleanupGuard {
    fn drop(&mut self) {
        // A poisoned map keeps the ticket counted as cleaning, which only
        // refuses lends and reopens for it: the safe side.
        if let Ok(mut lends) = self.lends.lock() {
            Lends::uncount(&mut lends.cleaning, self.ticket);
        }
    }
}

/// What a ticket's lends mean for closing and reopening it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LendState {
    /// A lend is running: a close is not confirmed and a reopen waits.
    pub running: bool,
    /// A lend failed without an answer and is not yet withdrawn: a reopen
    /// ends the ticket's leases first, and withdraws it.
    pub uncertain: bool,
}

/// One lend running for a ticket, from before the gateway checked the
/// ticket until the broker answered. It is moved into the task that calls
/// the broker, so dropping the tool call that started it does not end it
/// before the broker has answered.
struct LendGuard {
    lends: InFlight,
    ticket: Id,
    /// The lease ID of a broker call that ended without an answer and
    /// could not be withdrawn.
    uncertain: Option<Id>,
}
impl Drop for LendGuard {
    fn drop(&mut self) {
        // A poisoned map only keeps the ticket counted as lending, which
        // leaves its closure unconfirmed: the safe side.
        if let Ok(mut lends) = self.lends.lock() {
            Lends::uncount(&mut lends.running, self.ticket);
            if let Some(id) = self.uncertain {
                lends.uncertain.entry(self.ticket).or_default().insert(id);
            }
        }
    }
}

impl Gateway {
    /// What `ticket`'s lends mean for closing and reopening it.
    pub(super) fn lending_for(&self, ticket: Id) -> Result<LendState> {
        let lends = self.lends.lock().map_err(poisoned("lends"))?;
        Ok(LendState {
            running: lends.running.contains_key(&ticket),
            uncertain: lends.uncertain.contains_key(&ticket),
        })
    }
    /// A close of `ticket` is about to end its leases. Called under the
    /// state lock with the write that closed it, so no reopen or lend can
    /// come between.
    pub(super) fn begin_close_cleanup(&self, ticket: Id) -> Result<CleanupGuard> {
        Lends::count(
            &mut self.lends.lock().map_err(poisoned("lends"))?.cleaning,
            ticket,
        );
        Ok(CleanupGuard {
            lends: self.lends.clone(),
            ticket,
        })
    }
    /// A reopen of `ticket` begins: refused while a lend, a close's cleanup
    /// or another reopen is under way for it; held until it is written.
    pub(super) fn begin_reopen(&self, ticket: Id) -> Result<(CleanupGuard, LendState)> {
        let mut lends = self.lends.lock().map_err(poisoned("lends"))?;
        check(
            !lends.running.contains_key(&ticket) && !lends.cleaning.contains_key(&ticket),
            GatewayError::Conflict(
                "a credential is being lent for this ticket, or its leases are being ended; try again in a moment",
            ),
        )?;
        let state = LendState {
            running: false,
            uncertain: lends.uncertain.contains_key(&ticket),
        };
        Lends::count(&mut lends.cleaning, ticket);
        Ok((
            CleanupGuard {
                lends: self.lends.clone(),
                ticket,
            },
            state,
        ))
    }
    /// The lease IDs of `ticket`'s lends not yet withdrawn.
    pub(super) fn uncertain_lends(&self, ticket: Id) -> Result<Vec<Id>> {
        let lends = self.lends.lock().map_err(poisoned("lends"))?;
        Ok(lends
            .uncertain
            .get(&ticket)
            .map(|ids| ids.iter().copied().collect())
            .unwrap_or_default())
    }
    /// The broker withdrew `withdrawn`, lends for `ticket`.
    pub(super) fn lends_withdrawn(&self, ticket: Id, withdrawn: &[Id]) -> Result<()> {
        let mut lends = self.lends.lock().map_err(poisoned("lends"))?;
        if let Some(ids) = lends.uncertain.get_mut(&ticket) {
            for id in withdrawn {
                ids.remove(id);
            }
            if ids.is_empty() {
                lends.uncertain.remove(&ticket);
            }
        }
        Ok(())
    }
}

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

    /// Count a lend for `ticket` in flight if it is open and assigned to
    /// `agent`. Checked and counted under the state lock, so a close
    /// written after it sees the lend, and one written before refuses it.
    fn start_lend(&self, agent: &str, ticket: Id) -> Result<LendGuard> {
        let store = self.base.lock()?;
        check(
            store.ticket(ticket)?.is_some_and(|stored| {
                stored.ticket.status.is_open()
                    && stored.ticket.assignee == Party::Agent(agent.to_owned())
            }),
            GatewayError::Denied("the ticket this conversation works on is closed or reassigned"),
        )?;
        let mut lends = self.base.lends.lock().map_err(poisoned("lends"))?;
        check(
            !lends.cleaning.contains_key(&ticket),
            GatewayError::Conflict("this ticket's leases are being ended; try again in a moment"),
        )?;
        Lends::count(&mut lends.running, ticket);
        drop(lends);
        Ok(LendGuard {
            lends: self.base.lends.clone(),
            ticket,
            uncertain: None,
        })
    }

    /// `lender` lends a credential for `ticket`, the open ticket it works
    /// in the calling conversation. Lending after the ticket closed is
    /// refused. A close written while the lend runs is not confirmed, and
    /// the ticket cannot reopen until the broker has answered. The gateway
    /// names the lease's ID, so if the call fails without an answer it
    /// withdraws the lend: the broker ends a lease made with that ID and
    /// refuses the lend if it runs later. Until a withdrawal succeeds, the
    /// ticket's closure is not confirmed and a reopen withdraws it first.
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
        let lending = self.start_lend(lender, ticket)?;
        let terms = a206_vault::LeaseTerms {
            credential: terms.credential,
            recipient: terms.recipient,
            ticket,
            destinations: terms.destinations,
            expires_at: crate::provider::now().saturating_add(terms.lasts_secs),
            max_uses: terms.max_uses,
            business_case: terms.business_case,
        };
        // The call, and the cleanup after it, run in their own task holding
        // the guard, so the ticket counts as lending until both are done,
        // even if this call is dropped; awaited below, detached only when
        // this future is.
        let this = self.clone();
        let lender = lender.to_owned();
        tokio::spawn(async move {
            // Move the whole guard in; a field alone would leave it behind.
            let mut lending = lending;
            let id = Id::new_v4();
            // A lend never sent (no broker, or one too old) made no lease.
            let made = crate::provider::lend(&root, pairing.as_ref(), lender, terms, id).await?;
            // Only the broker's own refusal says no lease was made. Without
            // an answer, the lend may still run in the broker: withdraw it,
            // and keep it for the ticket's cleanup if that fails too.
            let answered = matches!(
                made,
                Ok(_)
                    | Err(crate::provider::ProviderError::Broker(
                        a206_broker::ClientError::Broker(_)
                    ))
            );
            if !answered
                && let Err(error) =
                    crate::provider::withdraw_lease(&root, pairing.as_ref(), id).await
            {
                crate::error::handle("withdraw_lease", &error);
                lending.uncertain = Some(id);
            }
            let lease = made?;
            // A close written while this lend ran left its closure
            // unconfirmed, and the ticket cannot reopen before this task
            // ends; end the lease now rather than at its time limit.
            let closed = {
                let store = this.base.lock()?;
                !store
                    .ticket(ticket)?
                    .is_some_and(|stored| stored.ticket.status.is_open())
            };
            if closed {
                if let Err(error) =
                    crate::provider::end_ticket_leases(&root, pairing.as_ref(), ticket).await
                {
                    crate::error::handle("end_ticket_leases", &error);
                }
                return Err(GatewayError::Conflict(
                    "the ticket closed while the credential was being lent; the lease ends before it can reopen",
                ));
            }
            Ok(lease)
        })
        .await?
    }

    /// The credentials `agent` may use or lend now (AUTH-084), and whether
    /// the vault left some out.
    pub async fn credentials(
        &self,
        agent: &str,
    ) -> Result<(Vec<a206_vault::AgentCredential>, bool)> {
        let (root, pairing) = self.broker()?;
        Ok(crate::provider::agent_credentials(&root, pairing.as_ref(), agent.to_owned()).await?)
    }

    /// `manager` switches `agent`'s credential access on or off, on
    /// `credential` or on every credential listing it, with `reason`
    /// (AUTH-097, AGT-095). Only an agent the manager's definition routes
    /// to (its team, AGT-090) can be switched, never the manager itself;
    /// the broker keeps entries the user disabled (AUTH-098).
    pub async fn switch(
        &self,
        manager: &str,
        agent: &str,
        credential: Option<String>,
        enabled: bool,
        reason: String,
    ) -> Result<(a206_vault::SwitchOutcome, u32)> {
        check(
            a206_vault::valid_reason(&reason),
            GatewayError::Invalid("a reason of 1 to 512 bytes is required"),
        )?;
        let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
        let id = manager.to_owned();
        let found = tokio::task::spawn_blocking(move || crate::agents::find(&agents, &id)).await?;
        let manages =
            found.is_ok_and(|found| found.definition.routes.iter().any(|route| route == agent));
        check(
            manages && manager != agent,
            GatewayError::Denied(
                "you can switch only the credential access of agents you route tickets to",
            ),
        )?;
        let (root, pairing) = self.broker()?;
        Ok(crate::provider::switch_agent_entries(
            &root,
            pairing.as_ref(),
            a206_broker::Request::SwitchAgentEntries {
                agent: agent.to_owned(),
                credential,
                manager: manager.to_owned(),
                enabled,
                reason,
            },
        )
        .await?)
    }

    /// Refuse unless `actor` may act for `owner`: itself, or an agent its
    /// definition routes to (its team, AGT-090) that still exists. A route
    /// may outlive the agent it names; a deleted agent owns nothing (its
    /// credentials went to the user), and one given a credential would keep
    /// its ID from being used again. A disabled one keeps its credentials,
    /// disabled, which its manager may still maintain, but gets no new one
    /// (`creating`).
    async fn check_owner(&self, actor: &str, owner: &str, creating: bool) -> Result<()> {
        if actor != owner {
            let agents = self.base.state_dir(a206_core::agents::DIRECTORY)?;
            let (id, target) = (actor.to_owned(), owner.to_owned());
            let (found, owned_by) = tokio::task::spawn_blocking(move || {
                (
                    crate::agents::find(&agents, &id),
                    crate::agents::find(&agents, &target),
                )
            })
            .await?;
            check(
                found.is_ok_and(|found| found.definition.routes.iter().any(|r| r == owner)),
                GatewayError::Denied(
                    "you can change only your own credentials and those of agents you route tickets to",
                ),
            )?;
            // A route may outlive the agent it names: a deleted agent owns
            // nothing (its credentials went to the user), and one given a
            // credential would keep its ID from being used again. A disabled
            // one keeps its credentials, disabled, which its manager may
            // still maintain, but gets no new one.
            let owned_by = owned_by.map_err(|_| GatewayError::Denied("that agent was deleted"))?;
            check(
                !(creating && owned_by.definition.disabled),
                GatewayError::Denied("that agent is disabled, so it gets no new credential"),
            )?;
        }
        Ok(())
    }

    /// `actor` stores the value `handle` names, which its conversation
    /// `thread`'s current run removed from a tool result, as credential
    /// `name` owned by `owner` (AUTH-099). The value goes from the run's
    /// memory to the broker; the model only ever saw the handle. It starts
    /// with no destinations (AUTH-100).
    pub async fn store_owned(
        &self,
        actor: &str,
        owner: &str,
        thread: Id,
        handle: &str,
        name: String,
        label: String,
    ) -> Result<()> {
        self.check_owner(actor, owner, true).await?;
        let value = self.base.held.get(thread, handle)?.ok_or(GatewayError::NotFound(
            "no value with that handle was removed from this run's tool results; a value you have seen cannot be stored by an agent, the user enters it in the vault",
        ))?;
        let (root, pairing) = self.broker()?;
        crate::provider::store_owned(
            &root,
            pairing.as_ref(),
            a206_broker::Request::StoreOwned {
                owner: owner.to_owned(),
                actor: actor.to_owned(),
                name,
                label,
                value: a206_broker::WireSecret::new(value.to_string()),
            },
        )
        .await?;
        self.base.held.forget(thread, handle)?;
        Ok(())
    }

    /// `actor` changes a credential `owner` owns, or creates one for it
    /// (AUTH-092, AUTH-093): its own, or those of an agent its definition
    /// routes to (its team, AGT-090). The broker checks that `owner` owns
    /// the credential and records the change (AUTH-094). Returns a
    /// generated or rotated SSH key's public key.
    pub async fn change_owned(
        &self,
        actor: &str,
        owner: &str,
        change: a206_vault::OwnedChange,
    ) -> Result<Option<String>> {
        let generating = matches!(change, a206_vault::OwnedChange::Generate { .. });
        self.check_owner(actor, owner, generating).await?;
        let (root, pairing) = self.broker()?;
        Ok(crate::provider::change_owned(
            &root,
            pairing.as_ref(),
            a206_broker::Request::ChangeOwned {
                owner: owner.to_owned(),
                actor: actor.to_owned(),
                change,
            },
        )
        .await?)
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

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{
        AgentDraft, Command, ErrorKind, Function, Reply, Staffing, ToolBudget,
        tickets::{StatusChange, TicketChange, TicketDraft, TicketKind, TicketPriority},
    };

    fn word() -> String {
        Id::new_v4().simple().to_string()
    }
    async fn send(gateway: &Gateway, body: Command) -> Reply {
        gateway
            .request(a206_protocol::Request {
                id: Id::new_v4(),
                body,
            })
            .await
            .body
    }

    /// An agent changes only its own credentials and its team's: anything
    /// else is refused before the vault is asked.
    #[tokio::test]
    async fn an_agent_changes_only_its_own_and_its_teams_credentials() {
        let profile = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(profile.path()).unwrap();
        for (id, routes) in [
            ("coder", vec![]),
            ("gone", vec![]),
            ("lead", vec!["coder".to_owned(), "gone".to_owned()]),
        ] {
            let draft = AgentDraft {
                id: id.to_owned(),
                name: word(),
                role: word(),
                personality: None,
                function: Function::Code,
                instructions: String::new(),
                model: None,
                helper_models: vec![],
                capabilities: None,
                everywhere: Default::default(),
                tool_permissions: Default::default(),
                routes,
                reviewers: vec![],
                skills: vec![],
                max_active: 1,
                effort: None,
                accepts_from: vec![],
                avatar: None,
                disabled: false,
            };
            let saved = send(
                &gateway,
                Command::SaveAgent {
                    draft,
                    expected_digest: None,
                },
            )
            .await;
            assert_eq!(saved, Reply::Ok);
        }
        // A route left naming a deleted agent gives no access to it.
        let Reply::Agent(gone) = send(&gateway, Command::Agent { id: "gone".into() }).await else {
            panic!("no agent");
        };
        let deleted = send(
            &gateway,
            Command::DeleteAgent {
                id: "gone".into(),
                expected_digest: gone.digest,
            },
        )
        .await;
        assert_eq!(deleted, Reply::Ok);
        let lending = gateway.lending();
        let delete = || a206_vault::OwnedChange::Delete { name: word() };
        for (actor, owner) in [
            ("coder", "lead"),
            ("lead", "stranger"),
            ("stranger", "coder"),
            ("lead", "gone"),
        ] {
            assert!(
                matches!(
                    lending.change_owned(actor, owner, delete()).await,
                    Err(GatewayError::Denied(_))
                ),
                "{actor} for {owner}"
            );
        }
        // Its own and its team's reach the vault, which this user lacks.
        for (actor, owner) in [("lead", "lead"), ("lead", "coder"), ("coder", "coder")] {
            assert!(
                matches!(
                    lending.change_owned(actor, owner, delete()).await,
                    Err(GatewayError::NotFound(_))
                ),
                "{actor} for {owner}"
            );
        }
        // A disabled teammate gets no new credential, but its manager still
        // maintains the ones it has.
        let Reply::Agent(coder) = send(&gateway, Command::Agent { id: "coder".into() }).await
        else {
            panic!("no agent");
        };
        let mut draft = coder.definition.clone();
        draft.disabled = true;
        let saved = send(
            &gateway,
            Command::SaveAgent {
                draft,
                expected_digest: Some(coder.digest),
            },
        )
        .await;
        assert_eq!(saved, Reply::Ok);
        let generate = a206_vault::OwnedChange::Generate {
            name: word(),
            label: word(),
            secret: a206_vault::Generated::SshKey,
            destinations: vec![],
        };
        assert!(matches!(
            lending.change_owned("lead", "coder", generate).await,
            Err(GatewayError::Denied(_))
        ));
        assert!(matches!(
            lending.change_owned("lead", "coder", delete()).await,
            Err(GatewayError::NotFound(_))
        ));
    }

    /// Only a value this run removed can be stored, by its handle; one
    /// held for another conversation's run names nothing here.
    #[tokio::test]
    async fn only_a_held_value_of_this_run_is_stored() {
        let profile = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(profile.path()).unwrap();
        let lending = gateway.lending();
        let (run, other) = (Id::new_v4(), Id::new_v4());
        let handle = gateway.held.hold(other, &word()).unwrap();
        let store = |thread, handle: String| {
            let lending = lending.clone();
            async move {
                lending
                    .store_owned("boss", "boss", thread, &handle, word(), word())
                    .await
            }
        };
        let no_value = |result: Result<()>| matches!(result, Err(GatewayError::NotFound(why)) if why.contains("handle"));
        assert!(no_value(store(run, handle.clone()).await));
        assert!(no_value(store(run, "held-000000000000".into()).await));
        // Held for this run, it goes on to the vault, which this user lacks,
        // and stays held for a retry.
        let handle = gateway.held.hold(run, &word()).unwrap();
        let result = store(run, handle.clone()).await;
        assert!(
            matches!(&result, Err(GatewayError::NotFound(why)) if why.contains("vault")),
            "{result:?}"
        );
        assert!(gateway.held.get(run, &handle).unwrap().is_some());
    }

    /// A lend in flight keeps its ticket's closure from vouching for its
    /// leases and the ticket from reopening; one that failed unanswered is
    /// withdrawn when the ticket's leases end.
    #[tokio::test]
    async fn a_close_during_a_lend_is_not_confirmed() {
        let (profile, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let gateway = Gateway::open(profile.path()).unwrap();
        let Reply::Project(project) = send(
            &gateway,
            Command::CreateProject {
                name: word(),
                root: workspace.path().to_path_buf(),
                create: false,
            },
        )
        .await
        else {
            panic!("no project");
        };
        let agent = "lead".to_owned();
        let draft = AgentDraft {
            id: agent.clone(),
            name: word(),
            role: word(),
            personality: None,
            function: Function::Code,
            instructions: String::new(),
            model: None,
            helper_models: vec![],
            capabilities: None,
            everywhere: Default::default(),
            tool_permissions: Default::default(),
            routes: vec![],
            reviewers: vec![],
            skills: vec![],
            max_active: 2,
            effort: None,
            accepts_from: vec![],
            avatar: None,
            disabled: false,
        };
        let saved = send(
            &gateway,
            Command::SaveAgent {
                draft,
                expected_digest: None,
            },
        )
        .await;
        assert_eq!(saved, Reply::Ok);
        let staffed = send(
            &gateway,
            Command::SetStaffing {
                staffing: Staffing {
                    agent: agent.clone(),
                    project: project.id,
                    capabilities: Default::default(),
                    tool_permissions: Default::default(),
                    budget: ToolBudget::default(),
                    daily_tokens: None,
                    default: false,
                },
                expected: None,
            },
        )
        .await;
        assert_eq!(staffed, Reply::Ok);
        let opened = |title: &str| Command::OpenTicket {
            draft: TicketDraft {
                project: project.id,
                kind: TicketKind::Task,
                title: title.into(),
                brief: word(),
                acceptance: vec![],
                priority: TicketPriority::Normal,
                owner: Party::Agent(agent.clone()),
                parent: None,
                depends_on: Default::default(),
                links: vec![],
                backlog: false,
            },
        };
        let Reply::Ticket(view) = send(&gateway, opened("t")).await else {
            panic!("no ticket");
        };
        let ticket = view.ticket;
        let status = async |change: StatusChange| {
            let Reply::Ticket(now) = send(&gateway, Command::Ticket { id: ticket.id }).await else {
                panic!("no ticket");
            };
            send(
                &gateway,
                Command::ChangeTicket {
                    id: ticket.id,
                    expected_revision: Some(now.ticket.revision),
                    change: TicketChange::Status(change),
                },
            )
            .await
        };

        let lending = gateway.lending();
        // While a close or reopen ends its leases, no lend starts and no
        // other reopen runs, so a late cleanup never ends a newer lease.
        let cleaning = gateway.begin_close_cleanup(ticket.id).unwrap();
        assert!(lending.start_lend(&agent, ticket.id).is_err());
        assert!(gateway.begin_reopen(ticket.id).is_err());
        drop(cleaning);
        let (reopening, _) = gateway.begin_reopen(ticket.id).unwrap();
        assert!(gateway.begin_reopen(ticket.id).is_err());
        assert!(lending.start_lend(&agent, ticket.id).is_err());
        drop(reopening);
        let guard = lending.start_lend(&agent, ticket.id).unwrap();
        // Only the assignee of an open ticket lends for it.
        assert!(lending.start_lend("other", ticket.id).is_err());
        assert!(matches!(
            status(StatusChange::Cancel { reason: word() }).await,
            Reply::Ticket(_)
        ));
        assert!(
            !gateway
                .lock()
                .unwrap()
                .ticket_closure_confirmed(ticket.id)
                .unwrap()
        );
        // Closed now, so no new lend starts for it.
        assert!(lending.start_lend(&agent, ticket.id).is_err());
        let Reply::Error(refused) = status(StatusChange::Reopen).await else {
            panic!("reopened while a lend was in flight");
        };
        assert_eq!(refused.kind, ErrorKind::Conflict);
        drop(guard);
        assert_eq!(
            gateway.lending_for(ticket.id).unwrap(),
            LendState::default()
        );
        assert!(matches!(
            status(StatusChange::Reopen).await,
            Reply::Ticket(_)
        ));
        // With no lend in flight, a close is confirmed.
        assert!(matches!(
            status(StatusChange::Cancel { reason: word() }).await,
            Reply::Ticket(_)
        ));
        assert!(
            gateway
                .lock()
                .unwrap()
                .ticket_closure_confirmed(ticket.id)
                .unwrap()
        );

        // A lend that failed without the broker's answer, and could not be
        // withdrawn then, is withdrawn when the ticket's leases end: until
        // then the ticket reopens only after withdrawing it.
        assert!(matches!(
            status(StatusChange::Reopen).await,
            Reply::Ticket(_)
        ));
        let mut failed = lending.start_lend(&agent, ticket.id).unwrap();
        let unanswered = Id::new_v4();
        failed.uncertain = Some(unanswered);
        drop(failed);
        let state = gateway.lending_for(ticket.id).unwrap();
        assert!(state.uncertain && !state.running);
        assert_eq!(
            gateway.uncertain_lends(ticket.id).unwrap(),
            vec![unanswered]
        );
        // Reopening an open ticket is refused without touching its leases,
        // so the lend stays to withdraw when it closes.
        assert!(matches!(
            status(StatusChange::Reopen).await,
            Reply::Error(_)
        ));
        assert!(gateway.lending_for(ticket.id).unwrap().uncertain);
        // Without a vault no lease was made, so the close withdraws it at
        // once and is confirmed.
        assert!(matches!(
            status(StatusChange::Cancel { reason: word() }).await,
            Reply::Ticket(_)
        ));
        assert!(
            gateway
                .lock()
                .unwrap()
                .ticket_closure_confirmed(ticket.id)
                .unwrap()
        );
        assert_eq!(
            gateway.lending_for(ticket.id).unwrap(),
            LendState::default()
        );

        // A lend never sent, here for want of a broker to reach, leaves
        // nothing to withdraw.
        assert!(matches!(
            status(StatusChange::Reopen).await,
            Reply::Ticket(_)
        ));
        let vault = a206_broker::vault_path(profile.path());
        std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
        std::fs::write(&vault, b"").unwrap();
        let terms = LendTerms {
            credential: word(),
            recipient: agent.clone(),
            destinations: vec!["https://api.example.test".into()],
            lasts_secs: 60,
            max_uses: None,
            business_case: word(),
        };
        assert!(lending.lend(&agent, Some(ticket.id), terms).await.is_err());
        assert_eq!(
            gateway.lending_for(ticket.id).unwrap(),
            LendState::default()
        );
    }
}
