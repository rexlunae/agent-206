//! What an agent sees of the vault (AUTH-084): only the credentials it may
//! use or lend right now, by name, kind and destinations, never their
//! values or the rest of their metadata. Pure rules; the broker gathers the
//! vault's state and answers the gateway with this view.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    AccessContext, AgentLevel, AgentList, CredentialKind, CredentialMeta, Lease, agent_may_use,
};

/// The most credentials one view lists; `more` says when some were left out.
pub const MAX_AGENT_CREDENTIALS: usize = 256;

/// One credential an agent may use or lend (AUTH-084).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCredential {
    pub name: String,
    pub kind: CredentialKind,
    /// Where the agent may use it: every destination the credential is bound
    /// to when it is listed, otherwise those of the leases it holds.
    pub destinations: Vec<String>,
    /// Its level on the credential's access list; `None` when it holds the
    /// credential only through leases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<AgentLevel>,
    /// The live leases it holds for the credential.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leases: Vec<HeldLease>,
    /// The agent owns it (AUTH-091). An owned credential is listed even
    /// while it cannot be used, with `level` then `None`, so its owner
    /// knows it holds it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owned: bool,
}

/// A live lease as its recipient sees it: no business case or lender's
/// other terms, only what bounds its own use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldLease {
    pub id: Uuid,
    pub ticket: Uuid,
    pub destinations: Vec<String>,
    pub expires_at: u64,
    /// Uses left, for a lease with a maximum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses_left: Option<u32>,
}

/// The credentials `agent` may use or lend at `now`, and those it owns, in
/// name order, at most [`MAX_AGENT_CREDENTIALS`]; `true` when more were
/// left out. A credential the agent could not use now is left out unless it
/// owns it: agent access off, credential disabled, entry disabled, listed
/// only `lease` without a live lease, or a policy no agent use passes
/// (AUTH-081). Each credential comes with its owning agent, if any.
pub fn agent_view<'a>(
    agent_access: bool,
    credentials: impl IntoIterator<Item = (&'a str, &'a CredentialMeta, &'a AgentList, Option<&'a str>)>,
    leases: &[Lease],
    agent: &str,
    now: u64,
) -> (Vec<AgentCredential>, bool) {
    let mut view: Vec<AgentCredential> = Vec::new();
    if !agent_access {
        return (view, false);
    }
    for (name, meta, list, owner) in credentials {
        let owned = owner == Some(agent);
        // The same policy check every agent use passes (AUTH-081).
        if meta.authorize(true, &AccessContext::default()).is_err() {
            if owned {
                view.push(unusable(name, meta));
            }
            continue;
        }
        let level = match agent_may_use(list, agent) {
            Ok(level) => Some(level),
            // A disabled entry refuses even leased uses (AUTH-097).
            Err(crate::Denial::AgentEntryDisabled) => {
                if owned {
                    view.push(unusable(name, meta));
                }
                continue;
            }
            Err(_) => None,
        };
        let held: Vec<HeldLease> = leases
            .iter()
            .filter(|l| l.terms.credential == name && l.terms.recipient == agent && l.is_live(now))
            .map(|l| HeldLease {
                id: l.id,
                ticket: l.terms.ticket,
                destinations: bound(&l.terms.destinations, meta),
                expires_at: l.terms.expires_at,
                uses_left: l.terms.max_uses.map(|max| max.saturating_sub(l.uses)),
            })
            .collect();
        let destinations = if level.is_some() {
            meta.destinations.clone()
        } else {
            let mut leased: Vec<String> = Vec::new();
            for destination in held.iter().flat_map(|l| &l.destinations) {
                if !leased.contains(destination) {
                    leased.push(destination.clone());
                }
            }
            leased
        };
        // An owner that may not use it directly still sees the leases it
        // holds; without either it sees the credential as unusable.
        if owned && level.is_none() && destinations.is_empty() {
            view.push(unusable(name, meta));
            continue;
        }
        if level.is_none() && destinations.is_empty() {
            continue;
        }
        view.push(AgentCredential {
            name: name.to_owned(),
            kind: meta.kind,
            destinations,
            level,
            leases: held,
            owned,
        });
    }
    view.sort_by(|a, b| a.name.cmp(&b.name));
    let more = view.len() > MAX_AGENT_CREDENTIALS;
    view.truncate(MAX_AGENT_CREDENTIALS);
    (view, more)
}

/// An owned credential its owner cannot use now: shown with its
/// destinations, so the owner can still manage it, and no level.
fn unusable(name: &str, meta: &CredentialMeta) -> AgentCredential {
    AgentCredential {
        name: name.to_owned(),
        kind: meta.kind,
        destinations: meta.destinations.clone(),
        level: None,
        leases: Vec::new(),
        owned: true,
    }
}

/// A lease's destinations the credential is still bound to: a use anywhere
/// else is refused, so the agent is not shown it.
fn bound(destinations: &[String], meta: &CredentialMeta) -> Vec<String> {
    destinations
        .iter()
        .filter(|d| meta.destinations.contains(d))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccessPolicy, AgentEntry, EntryDisabler, LeaseState, LeaseTerms};

    const NOW: u64 = 1_000_000;

    fn word() -> String {
        Uuid::new_v4().simple().to_string()
    }
    fn meta(destinations: &[&str]) -> CredentialMeta {
        CredentialMeta {
            label: word(),
            kind: CredentialKind::ApiKey,
            policy: AccessPolicy::Always,
            description: Some(word()),
            disabled: false,
            destinations: destinations.iter().map(|d| (*d).to_owned()).collect(),
        }
    }
    fn entry(level: AgentLevel) -> AgentEntry {
        AgentEntry {
            level,
            disabled: None,
        }
    }
    fn lease(credential: &str, recipient: &str, destinations: &[&str]) -> Lease {
        Lease {
            id: Uuid::new_v4(),
            lender: word(),
            terms: LeaseTerms {
                credential: credential.to_owned(),
                recipient: recipient.to_owned(),
                ticket: Uuid::new_v4(),
                destinations: destinations.iter().map(|d| (*d).to_owned()).collect(),
                expires_at: NOW + 60,
                max_uses: Some(3),
                business_case: word(),
            },
            made_at: NOW - 1,
            uses: 1,
            spent_at: None,
            state: LeaseState::Live,
        }
    }

    /// An agent sees what it may use now, by name, kind and destinations,
    /// and nothing it could not use.
    #[test]
    fn an_agent_sees_only_what_it_may_use_or_lend() {
        let agent = word();
        let (a, b) = (
            "https://a.example".to_owned(),
            "https://b.example".to_owned(),
        );
        let both = meta(&[&a, &b]);
        let mut off = meta(&[&a]);
        off.disabled = true;
        let mut asks = meta(&[&a]);
        asks.policy = AccessPolicy::WithApproval;
        let listed = |level| AgentList::from([(agent.clone(), entry(level))]);
        let mut disabled = listed(AgentLevel::Use);
        disabled.get_mut(&agent).unwrap().disabled = Some(EntryDisabler::User);
        let others = AgentList::from([(word(), entry(AgentLevel::Lend))]);
        let creds: Vec<(String, CredentialMeta, AgentList)> = vec![
            ("lends".into(), both.clone(), listed(AgentLevel::Lend)),
            ("uses".into(), both.clone(), listed(AgentLevel::Use)),
            (
                "only-leases".into(),
                both.clone(),
                listed(AgentLevel::Lease),
            ),
            ("leased".into(), both.clone(), listed(AgentLevel::Lease)),
            ("lent-unlisted".into(), both.clone(), others.clone()),
            ("someone-elses".into(), both.clone(), others),
            ("credential-off".into(), off, listed(AgentLevel::Use)),
            ("needs-approval".into(), asks, listed(AgentLevel::Use)),
            ("entry-off".into(), both.clone(), disabled),
        ];
        let mut ended = lease("leased", &agent, &[&a]);
        ended.state = LeaseState::Revoked {
            by: crate::LeaseEnd::Lender,
            at: NOW - 1,
        };
        let leases = vec![
            lease("leased", &agent, &[&b]),
            ended,
            lease("lent-unlisted", &agent, &[&a, "https://unbound.example"]),
            lease("someone-elses", &word(), &[&a]),
            lease("entry-off", &agent, &[&a]),
        ];
        let iter = || creds.iter().map(|(n, m, l)| (n.as_str(), m, l, None));
        let (view, more) = agent_view(true, iter(), &leases, &agent, NOW);
        assert!(!more);
        let names: Vec<&str> = view.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["leased", "lends", "lent-unlisted", "uses"]);
        let find = |name: &str| view.iter().find(|c| c.name == name).unwrap();
        assert_eq!(find("lends").level, Some(AgentLevel::Lend));
        assert_eq!(find("lends").destinations, [a.clone(), b.clone()]);
        assert_eq!(find("uses").level, Some(AgentLevel::Use));
        // Through leases alone it sees only the leased, still-bound
        // destinations, with what bounds its use.
        assert_eq!(find("leased").level, None);
        assert_eq!(find("leased").destinations, std::slice::from_ref(&b));
        assert_eq!(find("leased").leases.len(), 1);
        assert_eq!(find("leased").leases[0].uses_left, Some(2));
        assert_eq!(find("lent-unlisted").destinations, std::slice::from_ref(&a));
        // No values or user-written metadata travel.
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains(&both.label));
        assert!(!json.contains(both.description.as_deref().unwrap()));
        assert!(!json.contains("business_case"));
        // With agent access off it sees nothing.
        let (view, _) = agent_view(false, iter(), &leases, &agent, NOW);
        assert!(view.is_empty());
    }

    #[test]
    fn a_long_view_is_cut_and_says_so() {
        let agent = word();
        let list = AgentList::from([(agent.clone(), entry(AgentLevel::Use))]);
        let m = meta(&["https://a.example"]);
        let names: Vec<String> = (0..=MAX_AGENT_CREDENTIALS)
            .map(|i| format!("c{i:04}"))
            .collect();
        let (view, more) = agent_view(
            true,
            names.iter().map(|n| (n.as_str(), &m, &list, None)),
            &[],
            &agent,
            NOW,
        );
        assert!(more);
        assert_eq!(view.len(), MAX_AGENT_CREDENTIALS);
        assert_eq!(view[0].name, "c0000");
    }

    /// An agent sees what it owns even while it cannot use it, marked as
    /// owned, and never another agent's credential as its own.
    #[test]
    fn an_owner_sees_its_credentials_even_while_it_cannot_use_them() {
        let agent = word();
        let other = word();
        let a = "https://a.example".to_owned();
        let mine = AgentList::from([(agent.clone(), entry(AgentLevel::Lend))]);
        let mut off = meta(&[&a]);
        off.disabled = true;
        let mut entry_off = mine.clone();
        entry_off.get_mut(&agent).unwrap().disabled = Some(EntryDisabler::User);
        let creds: Vec<(String, CredentialMeta, AgentList, Option<String>)> = vec![
            (
                "usable".into(),
                meta(&[&a]),
                mine.clone(),
                Some(agent.clone()),
            ),
            ("disabled".into(), off, mine.clone(), Some(agent.clone())),
            (
                "entry-off".into(),
                meta(&[&a]),
                entry_off,
                Some(agent.clone()),
            ),
            (
                "unlisted".into(),
                meta(&[]),
                AgentList::new(),
                Some(agent.clone()),
            ),
            ("theirs".into(), meta(&[&a]), mine, Some(other.clone())),
        ];
        let (view, _) = agent_view(
            true,
            creds
                .iter()
                .map(|(n, m, l, o)| (n.as_str(), m, l, o.as_deref())),
            &[],
            &agent,
            NOW,
        );
        let find = |name: &str| view.iter().find(|c| c.name == name).unwrap();
        assert_eq!(view.len(), 5);
        assert!(find("usable").owned);
        assert_eq!(find("usable").level, Some(AgentLevel::Lend));
        for name in ["disabled", "entry-off", "unlisted"] {
            assert!(find(name).owned, "{name}");
            assert_eq!(find(name).level, None, "{name}");
        }
        assert_eq!(find("disabled").destinations, std::slice::from_ref(&a));
        assert!(!find("theirs").owned);
        // An owner the user limited to leases sees the lease it holds, on
        // the leased destination only, not every bound one.
        let b = "https://b.example".to_owned();
        let leased_only = AgentList::from([(agent.clone(), entry(AgentLevel::Lease))]);
        let both = meta(&[&a, &b]);
        let lease = lease("leased-owner", &agent, &[&b]);
        let (view, _) = agent_view(
            true,
            [("leased-owner", &both, &leased_only, Some(agent.as_str()))],
            std::slice::from_ref(&lease),
            &agent,
            NOW,
        );
        assert_eq!(view.len(), 1);
        assert!(view[0].owned);
        assert_eq!(view[0].level, None);
        assert_eq!(view[0].destinations, std::slice::from_ref(&b));
        assert_eq!(view[0].leases.len(), 1);
    }
}
