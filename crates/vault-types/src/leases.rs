//! Credential leases (AUTH-085 – AUTH-089): an agent listed `lend` lends a
//! credential to another agent of the same gateway for one ticket, some of
//! the credential's destinations and a bounded time. Pure data and rules;
//! the vault stores the leases and the broker spends them.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{AgentLevel, AgentList, Denial, agent_may_use, valid_agent_id};

/// The longest a lease may run (AUTH-085).
pub const MAX_LEASE_SECS: u64 = 7 * 24 * 60 * 60;
/// The longest business case a lease may give (AUTH-085).
pub const MAX_BUSINESS_CASE: usize = 2048;
/// How many leases the vault keeps, live and recently ended together.
pub const MAX_LEASES: usize = 256;
/// How long an ended lease stays listed before the vault forgets it.
pub const KEEP_ENDED_SECS: u64 = 7 * 24 * 60 * 60;

/// What a lender asks for. The gateway fills in the ticket the lender is
/// working on; the broker checks the rest against the vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseTerms {
    pub credential: String,
    pub recipient: String,
    pub ticket: Uuid,
    /// A non-empty subset of the credential's destinations.
    pub destinations: Vec<String>,
    /// Unix seconds; at most [`MAX_LEASE_SECS`] after the lease is made.
    pub expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    /// Why the ticket needs it: 1 byte to [`MAX_BUSINESS_CASE`].
    pub business_case: String,
}

/// Why a lease ended before it expired.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseEnd {
    /// The user revoked it.
    User,
    /// The lender revoked it.
    Lender,
    /// The lender lost its `lend` level (AUTH-088).
    LendRemoved,
    /// Its ticket closed (AUTH-085).
    TicketClosed,
    /// Its lender or recipient was deleted.
    AgentDeleted,
    /// The gateway withdrew a lend it never heard the answer to.
    Withdrawn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LeaseState {
    /// Waiting for the user, because the recipient is not on the
    /// credential's access list (AUTH-086).
    Pending,
    Live,
    Refused {
        at: u64,
    },
    Revoked {
        by: LeaseEnd,
        at: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub id: Uuid,
    pub lender: String,
    pub terms: LeaseTerms,
    pub made_at: u64,
    #[serde(default)]
    pub uses: u32,
    /// When its last allowed use was spent, for a lease with `max_uses`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent_at: Option<u64>,
    pub state: LeaseState,
}

impl Lease {
    /// Whether a use at `now` may rely on this lease.
    pub fn is_live(&self, now: u64) -> bool {
        self.state == LeaseState::Live
            && now < self.terms.expires_at
            && self.terms.max_uses.is_none_or(|max| self.uses < max)
    }

    /// Pending or live, and not yet expired or used up.
    pub fn is_open(&self, now: u64) -> bool {
        match self.state {
            LeaseState::Pending => now < self.terms.expires_at,
            LeaseState::Live => self.is_live(now),
            LeaseState::Refused { .. } | LeaseState::Revoked { .. } => false,
        }
    }

    /// How the lease stands at `now`, in words to the user.
    pub fn standing(&self, now: u64) -> &'static str {
        match self.state {
            LeaseState::Pending if self.is_open(now) => "waiting for you",
            LeaseState::Live if self.is_live(now) => "live",
            LeaseState::Pending | LeaseState::Live if now >= self.terms.expires_at => "expired",
            LeaseState::Pending | LeaseState::Live => "used up",
            LeaseState::Refused { .. } => "refused",
            LeaseState::Revoked { by, .. } => match by {
                LeaseEnd::User => "revoked by you",
                LeaseEnd::Lender => "revoked by its lender",
                LeaseEnd::LendRemoved => "ended: its lender may no longer lend",
                LeaseEnd::TicketClosed => "ended: its ticket closed",
                LeaseEnd::AgentDeleted => "ended: its lender or recipient was deleted",
                LeaseEnd::Withdrawn => "ended: the gateway withdrew the lend that made it",
            },
        }
    }

    /// When the lease stopped counting, if it has.
    fn ended_at(&self, now: u64) -> Option<u64> {
        match self.state {
            LeaseState::Refused { at } | LeaseState::Revoked { at, .. } => Some(at),
            _ if self.is_open(now) => None,
            // Used up: it ended with its last use.
            _ => Some(
                self.spent_at
                    .unwrap_or(self.terms.expires_at)
                    .min(self.terms.expires_at)
                    .min(now),
            ),
        }
    }

    /// Count one use at `now` relying on this lease.
    pub fn count_use(&mut self, now: u64) {
        self.uses = self.uses.saturating_add(1);
        if self.terms.max_uses.is_some_and(|max| self.uses >= max) {
            self.spent_at = Some(now);
        }
    }
}

/// Why a lease was not made or changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum LeaseRefusal {
    #[error("only an agent listed `lend` with its entry enabled may lend this credential")]
    NotLender,
    #[error("an agent cannot lend a credential to itself")]
    ToItself,
    #[error("the recipient is not a valid agent id")]
    Recipient,
    #[error("a lease needs some of the credential's own destinations and no others")]
    Destinations,
    #[error("a lease must expire in the future and within 7 days")]
    Expiry,
    #[error("a lease's maximum number of uses must be at least 1")]
    MaxUses,
    #[error("a lease needs a business case of 1 byte to 2 KiB")]
    BusinessCase,
    #[error(
        "the vault already keeps 256 leases, counting those that ended in the last 7 days; a new one fits once an ended lease is more than 7 days old"
    )]
    TooMany,
    #[error("no such lease")]
    NotFound,
    #[error("the lease is not waiting for approval")]
    NotPending,
    #[error("the lease has already ended")]
    Ended,
    #[error("only the lender or the user may revoke this lease")]
    NotYours,
    #[error("a lease with this ID already exists")]
    IdTaken,
    #[error("the gateway withdrew this lend before it was made")]
    Withdrawn,
    /// AGT-093: one ticket needs one lease of a credential per recipient;
    /// changing its terms means revoking it and lending again.
    #[error(
        "this credential is already lent to that agent for this ticket; revoke that lease first to lend it on other terms"
    )]
    AlreadyLent,
}

/// Make a lease from `lender` on `terms` (AUTH-085, AUTH-086). `list` is the
/// credential's access list and `destinations` its bound destinations. The
/// caller has already checked that agent access is on and the credential
/// enabled. A recipient on the list gets a live lease; any other waits for
/// the user.
pub fn lend(
    leases: &mut Vec<Lease>,
    list: &AgentList,
    destinations: &[String],
    lender: &str,
    terms: LeaseTerms,
    id: Uuid,
    now: u64,
) -> Result<Lease, LeaseRefusal> {
    if agent_may_use(list, lender) != Ok(AgentLevel::Lend) {
        return Err(LeaseRefusal::NotLender);
    }
    if !valid_agent_id(&terms.recipient) {
        return Err(LeaseRefusal::Recipient);
    }
    if terms.recipient == lender {
        return Err(LeaseRefusal::ToItself);
    }
    let mut asked = terms.destinations.clone();
    asked.sort();
    asked.dedup();
    if asked.is_empty()
        || asked.len() != terms.destinations.len()
        || !asked.iter().all(|d| destinations.contains(d))
    {
        return Err(LeaseRefusal::Destinations);
    }
    if terms.expires_at <= now || terms.expires_at - now > MAX_LEASE_SECS {
        return Err(LeaseRefusal::Expiry);
    }
    if terms.max_uses == Some(0) {
        return Err(LeaseRefusal::MaxUses);
    }
    if terms.business_case.trim().is_empty() || terms.business_case.len() > MAX_BUSINESS_CASE {
        return Err(LeaseRefusal::BusinessCase);
    }
    forget_old(leases, now);
    if leases.iter().any(|l| l.id == id) {
        return Err(LeaseRefusal::IdTaken);
    }
    if leases.iter().any(|l| {
        l.is_open(now)
            && l.terms.ticket == terms.ticket
            && l.terms.credential == terms.credential
            && l.terms.recipient == terms.recipient
    }) {
        return Err(LeaseRefusal::AlreadyLent);
    }
    if leases.len() >= MAX_LEASES {
        return Err(LeaseRefusal::TooMany);
    }
    let state = if list.contains_key(&terms.recipient) {
        LeaseState::Live
    } else {
        LeaseState::Pending
    };
    let lease = Lease {
        id,
        lender: lender.to_owned(),
        terms,
        made_at: now,
        uses: 0,
        spent_at: None,
        state,
    };
    leases.push(lease.clone());
    Ok(lease)
}

/// Drop leases that ended more than [`KEEP_ENDED_SECS`] ago. Listings apply
/// it too, so an old lease is never shown even before the next write.
pub fn forget_old(leases: &mut Vec<Lease>, now: u64) {
    leases.retain(|l| {
        l.ended_at(now)
            .is_none_or(|at| now.saturating_sub(at) <= KEEP_ENDED_SECS)
    });
}

/// The user approves (`true`) or refuses a pending lease (AUTH-086).
pub fn decide(leases: &mut [Lease], id: Uuid, approve: bool, now: u64) -> Result<(), LeaseRefusal> {
    let lease = leases
        .iter_mut()
        .find(|l| l.id == id)
        .ok_or(LeaseRefusal::NotFound)?;
    if lease.state != LeaseState::Pending {
        return Err(LeaseRefusal::NotPending);
    }
    if !lease.is_open(now) {
        return Err(LeaseRefusal::Ended);
    }
    lease.state = if approve {
        LeaseState::Live
    } else {
        LeaseState::Refused { at: now }
    };
    Ok(())
}

/// Revoke one lease: the user's at any time, the lender's only its own
/// (`by` is [`LeaseEnd::Lender`] with `lender` named) (AUTH-088).
pub fn revoke(
    leases: &mut [Lease],
    id: Uuid,
    lender: Option<&str>,
    now: u64,
) -> Result<(), LeaseRefusal> {
    let lease = leases
        .iter_mut()
        .find(|l| l.id == id)
        .ok_or(LeaseRefusal::NotFound)?;
    if lender.is_some_and(|a| a != lease.lender) {
        return Err(LeaseRefusal::NotYours);
    }
    if !lease.is_open(now) {
        return Err(LeaseRefusal::Ended);
    }
    let by = if lender.is_some() {
        LeaseEnd::Lender
    } else {
        LeaseEnd::User
    };
    lease.state = LeaseState::Revoked { by, at: now };
    Ok(())
}

/// End every open lease that `matches`, for `why`. Returns the leases it
/// ended, as they now are, so each can be recorded (AUTH-089).
pub fn end_where(
    leases: &mut [Lease],
    why: LeaseEnd,
    now: u64,
    matches: impl Fn(&Lease) -> bool,
) -> Vec<Lease> {
    let mut ended = Vec::new();
    for lease in leases.iter_mut() {
        if lease.is_open(now) && matches(lease) {
            lease.state = LeaseState::Revoked { by: why, at: now };
            ended.push(lease.clone());
        }
    }
    ended
}

/// Whether `agent` may use the credential with access list `list` for
/// `ticket` at `destination` (AUTH-081): listed `use` or `lend`, or holding
/// a live lease for that ticket and destination. A disabled entry refuses
/// even a leased use (AUTH-097). Returns the index of the lease relied on,
/// so the caller can count the use.
pub fn may_use(
    list: &AgentList,
    leases: &[Lease],
    credential: &str,
    agent: &str,
    ticket: Option<Uuid>,
    destination: &str,
    now: u64,
) -> Result<Option<usize>, Denial> {
    let listed = agent_may_use(list, agent);
    match listed {
        Ok(_) => return Ok(None),
        Err(Denial::AgentEntryDisabled) => return Err(Denial::AgentEntryDisabled),
        Err(_) => {}
    }
    let leased = ticket.and_then(|ticket| {
        leases.iter().position(|l| {
            l.terms.credential == credential
                && l.terms.recipient == agent
                && l.terms.ticket == ticket
                && l.terms.destinations.iter().any(|d| d == destination)
                && l.is_live(now)
        })
    });
    match leased {
        Some(index) => Ok(Some(index)),
        None => listed.map(|_| None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentEntry;

    const NOW: u64 = 1_000_000;

    fn list() -> AgentList {
        let entry = |level| AgentEntry {
            level,
            disabled: None,
        };
        AgentList::from([
            ("lender".to_owned(), entry(AgentLevel::Lend)),
            ("user".to_owned(), entry(AgentLevel::Use)),
            ("leaser".to_owned(), entry(AgentLevel::Lease)),
        ])
    }

    fn terms(recipient: &str, ticket: Uuid) -> LeaseTerms {
        LeaseTerms {
            credential: "gh".to_owned(),
            recipient: recipient.to_owned(),
            ticket,
            destinations: vec!["https://api.github.com".to_owned()],
            expires_at: NOW + 3600,
            max_uses: Some(2),
            business_case: "push the fix for the ticket".to_owned(),
        }
    }

    fn bound() -> Vec<String> {
        vec![
            "https://api.github.com".to_owned(),
            "https://github.com".to_owned(),
        ]
    }

    #[test]
    fn only_a_lender_lends_within_the_credentials_terms() {
        let mut leases = Vec::new();
        let ticket = Uuid::new_v4();
        let mut lend_as = |lender: &str, terms: LeaseTerms| {
            lend(
                &mut leases,
                &list(),
                &bound(),
                lender,
                terms,
                Uuid::new_v4(),
                NOW,
            )
        };
        assert_eq!(
            lend_as("user", terms("leaser", ticket)),
            Err(LeaseRefusal::NotLender)
        );
        assert_eq!(
            lend_as("leaser", terms("user", ticket)),
            Err(LeaseRefusal::NotLender)
        );
        assert_eq!(
            lend_as("lender", terms("lender", ticket)),
            Err(LeaseRefusal::ToItself)
        );
        assert_eq!(
            lend_as("lender", terms("no spaces", ticket)),
            Err(LeaseRefusal::Recipient)
        );
        for destinations in [
            vec![],
            vec!["https://evil.example".to_owned()],
            vec![
                "https://github.com".to_owned(),
                "https://github.com".to_owned(),
            ],
        ] {
            let t = LeaseTerms {
                destinations,
                ..terms("leaser", ticket)
            };
            assert_eq!(lend_as("lender", t), Err(LeaseRefusal::Destinations));
        }
        for expires_at in [NOW, NOW + MAX_LEASE_SECS + 1] {
            let t = LeaseTerms {
                expires_at,
                ..terms("leaser", ticket)
            };
            assert_eq!(lend_as("lender", t), Err(LeaseRefusal::Expiry));
        }
        let t = LeaseTerms {
            max_uses: Some(0),
            ..terms("leaser", ticket)
        };
        assert_eq!(lend_as("lender", t), Err(LeaseRefusal::MaxUses));
        for business_case in [" ".to_owned(), "x".repeat(MAX_BUSINESS_CASE + 1)] {
            let t = LeaseTerms {
                business_case,
                ..terms("leaser", ticket)
            };
            assert_eq!(lend_as("lender", t), Err(LeaseRefusal::BusinessCase));
        }
        // Listed recipients get a live lease; others wait for the user.
        assert_eq!(
            lend_as("lender", terms("leaser", ticket)).unwrap().state,
            LeaseState::Live
        );
        assert_eq!(
            lend_as("lender", terms("outsider", ticket)).unwrap().state,
            LeaseState::Pending
        );
        // One ticket gets one open lease of a credential per recipient
        // (AGT-093), pending or live; another ticket, recipient or
        // credential is a lease of its own.
        for recipient in ["leaser", "outsider"] {
            assert_eq!(
                lend_as("lender", terms(recipient, ticket)),
                Err(LeaseRefusal::AlreadyLent)
            );
        }
        lend_as("lender", terms("user", ticket)).unwrap();
        lend_as("lender", terms("leaser", Uuid::new_v4())).unwrap();
        let other = LeaseTerms {
            credential: "other".to_owned(),
            ..terms("leaser", ticket)
        };
        lend_as("lender", other).unwrap();
        // Once the lease ends, the ticket may lend it again.
        let open = leases
            .iter()
            .find(|l| {
                l.terms.recipient == "leaser"
                    && l.terms.ticket == ticket
                    && l.terms.credential == "gh"
            })
            .unwrap()
            .id;
        revoke(&mut leases, open, Some("lender"), NOW).unwrap();
        lend(
            &mut leases,
            &list(),
            &bound(),
            "lender",
            terms("leaser", ticket),
            Uuid::new_v4(),
            NOW,
        )
        .unwrap();
        // The gateway chooses the ID; one already held is refused.
        let id = Uuid::new_v4();
        let mut again = || {
            lend(
                &mut leases,
                &list(),
                &bound(),
                "lender",
                terms("leaser", Uuid::new_v4()),
                id,
                NOW,
            )
        };
        assert_eq!(again().unwrap().id, id);
        assert_eq!(again(), Err(LeaseRefusal::IdTaken));
    }

    #[test]
    fn a_leased_use_needs_its_ticket_destination_and_uses_left() {
        let mut leases = Vec::new();
        let ticket = Uuid::new_v4();
        let lease = lend(
            &mut leases,
            &list(),
            &bound(),
            "lender",
            terms("leaser", ticket),
            Uuid::new_v4(),
            NOW,
        )
        .unwrap();
        let api = "https://api.github.com";
        let check = |leases: &[Lease], agent: &str, ticket: Option<Uuid>, dest: &str, now: u64| {
            may_use(&list(), leases, "gh", agent, ticket, dest, now)
        };
        // Listed agents need no lease; strangers need one.
        assert_eq!(check(&leases, "user", None, api, NOW), Ok(None));
        assert_eq!(
            check(&leases, "stranger", Some(ticket), api, NOW),
            Err(Denial::AgentNotListed)
        );
        assert_eq!(
            check(&leases, "leaser", None, api, NOW),
            Err(Denial::LeaseRequired)
        );
        assert_eq!(
            check(&leases, "leaser", Some(Uuid::new_v4()), api, NOW),
            Err(Denial::LeaseRequired)
        );
        assert_eq!(
            check(&leases, "leaser", Some(ticket), "https://github.com", NOW),
            Err(Denial::LeaseRequired)
        );
        assert_eq!(
            check(&leases, "leaser", Some(ticket), api, NOW),
            Ok(Some(0))
        );
        assert_eq!(
            check(&leases, "leaser", Some(ticket), api, lease.terms.expires_at),
            Err(Denial::LeaseRequired)
        );
        leases[0].uses = 2;
        assert_eq!(
            check(&leases, "leaser", Some(ticket), api, NOW),
            Err(Denial::LeaseRequired)
        );
        // A disabled entry refuses even under a lease.
        leases[0].uses = 0;
        let mut paused = list();
        paused.get_mut("leaser").unwrap().disabled = Some(crate::EntryDisabler::User);
        assert_eq!(
            may_use(&paused, &leases, "gh", "leaser", Some(ticket), api, NOW),
            Err(Denial::AgentEntryDisabled)
        );
    }

    #[test]
    fn pending_leases_wait_for_the_user_and_revocation_is_immediate() {
        let mut leases = Vec::new();
        let ticket = Uuid::new_v4();
        let pending = lend(
            &mut leases,
            &list(),
            &bound(),
            "lender",
            terms("outsider", ticket),
            Uuid::new_v4(),
            NOW,
        )
        .unwrap();
        let api = "https://api.github.com";
        assert_eq!(
            may_use(&list(), &leases, "gh", "outsider", Some(ticket), api, NOW),
            Err(Denial::AgentNotListed)
        );
        decide(&mut leases, pending.id, true, NOW).unwrap();
        assert_eq!(
            decide(&mut leases, pending.id, true, NOW),
            Err(LeaseRefusal::NotPending)
        );
        assert_eq!(
            may_use(&list(), &leases, "gh", "outsider", Some(ticket), api, NOW),
            Ok(Some(0))
        );
        assert_eq!(
            revoke(&mut leases, pending.id, Some("someone"), NOW),
            Err(LeaseRefusal::NotYours)
        );
        revoke(&mut leases, pending.id, Some("lender"), NOW).unwrap();
        assert_eq!(
            leases[0].state,
            LeaseState::Revoked {
                by: LeaseEnd::Lender,
                at: NOW
            }
        );
        assert_eq!(
            revoke(&mut leases, pending.id, None, NOW),
            Err(LeaseRefusal::Ended)
        );
        assert_eq!(
            may_use(&list(), &leases, "gh", "outsider", Some(ticket), api, NOW),
            Err(Denial::AgentNotListed)
        );
        // Refusing ends a pending lease; closing the ticket ends the rest.
        let refused = lend(
            &mut leases,
            &list(),
            &bound(),
            "lender",
            terms("outsider", ticket),
            Uuid::new_v4(),
            NOW,
        )
        .unwrap();
        decide(&mut leases, refused.id, false, NOW).unwrap();
        lend(
            &mut leases,
            &list(),
            &bound(),
            "lender",
            terms("leaser", ticket),
            Uuid::new_v4(),
            NOW,
        )
        .unwrap();
        assert_eq!(
            end_where(&mut leases, LeaseEnd::TicketClosed, NOW, |l| l.terms.ticket
                == ticket)
            .len(),
            1
        );
        assert!(leases.iter().all(|l| !l.is_open(NOW)));
        // Ended leases are forgotten after a while.
        forget_old(&mut leases, NOW + KEEP_ENDED_SECS + 1);
        assert!(leases.is_empty());
    }

    #[test]
    fn the_vault_holds_a_bounded_number_of_leases() {
        let mut leases = Vec::new();
        for _ in 0..MAX_LEASES {
            lend(
                &mut leases,
                &list(),
                &bound(),
                "lender",
                terms("leaser", Uuid::new_v4()),
                Uuid::new_v4(),
                NOW,
            )
            .unwrap();
        }
        assert_eq!(
            lend(
                &mut leases,
                &list(),
                &bound(),
                "lender",
                terms("leaser", Uuid::new_v4()),
                Uuid::new_v4(),
                NOW
            ),
            Err(LeaseRefusal::TooMany)
        );
        let id = leases[0].id;
        revoke(&mut leases, id, None, NOW).unwrap();
        // Room comes back once ended leases age out.
        let later = NOW + KEEP_ENDED_SECS + 1;
        let t = LeaseTerms {
            expires_at: later + 60,
            ..terms("leaser", Uuid::new_v4())
        };
        assert!(
            lend(
                &mut leases,
                &list(),
                &bound(),
                "lender",
                t,
                Uuid::new_v4(),
                later
            )
            .is_ok()
        );
    }
}
