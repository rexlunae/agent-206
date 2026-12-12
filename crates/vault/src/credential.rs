//! Typed credentials stored with RustyClaw's key layout: metadata under
//! `cred:<name>`, values under `val:<name>` plus kind-specific suffixes.
use crate::{
    AccessContext, CredentialKind, CredentialMeta, Error, Secret, StepUpWindow, Vault, reserved,
    reserved_credential_name,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Instant};
use zeroize::Zeroizing;

const AGENT_ACCESS_KEY: &str = "__a206_agent_access";

/// Decrypted credential material. Never serialized, logged or sent to a client.
pub enum CredentialValue {
    Single(Secret),
    UserPass {
        username: Secret,
        password: Secret,
    },
    SshKeyPair {
        private_key: Secret,
        public_key: Secret,
    },
    FormFields(BTreeMap<String, Secret>),
    PaymentCard {
        cardholder: Secret,
        number: Secret,
        expiry: Secret,
        cvv: Secret,
        extra: BTreeMap<String, Secret>,
    },
}

impl std::fmt::Debug for CredentialValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl CredentialValue {
    fn fits(&self, kind: CredentialKind) -> bool {
        use CredentialKind as K;
        matches!(
            (self, kind),
            (Self::UserPass { .. }, K::UsernamePassword)
                | (Self::SshKeyPair { .. }, K::SshKey)
                | (Self::FormFields(_), K::FormAutofill)
                | (Self::PaymentCard { .. }, K::PaymentMethod)
                | (
                    Self::Single(_),
                    K::ApiKey | K::HttpPasskey | K::Token | K::SecureNote | K::Other
                )
        )
    }
}

#[derive(Serialize, Deserialize, zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
struct Card {
    #[serde(default)]
    cardholder: String,
    #[serde(default)]
    number: String,
    #[serde(default)]
    expiry: String,
    #[serde(default)]
    cvv: String,
}

fn exposed_map(map: &BTreeMap<String, Secret>) -> Zeroizing<String> {
    let plain: BTreeMap<&str, Zeroizing<String>> = map
        .iter()
        .map(|(k, v)| (k.as_str(), Zeroizing::new(v.expose(str::to_owned))))
        .collect();
    let plain: BTreeMap<&str, &str> = plain.iter().map(|(k, v)| (*k, v.as_str())).collect();
    Zeroizing::new(serde_json::to_string(&plain).unwrap_or_default())
}

fn secret_map(json: &Secret) -> Result<BTreeMap<String, Secret>, Error> {
    // Values deserialize straight into zeroizing buffers and are moved, not
    // copied, into `Secret`s, so no plaintext copy outlives this call.
    json.expose(|j| serde_json::from_str::<BTreeMap<String, Zeroizing<String>>>(j))
        .map(|m| {
            m.into_iter()
                .map(|(k, mut v)| (k, Secret::new(std::mem::take(&mut *v))))
                .collect()
        })
        .map_err(|_| Error::Corrupted)
}

pub(crate) fn meta_key(name: &str) -> String {
    format!("cred:{name}")
}
pub(crate) fn val_key(name: &str) -> String {
    format!("val:{name}")
}
/// Where a credential's agent access list is kept: a reserved key, so no
/// raw read or write can reach it.
pub(crate) fn agents_key(name: &str) -> String {
    format!("__a206_agents:{name}")
}
/// Which agent owns a credential (AUTH-091): a reserved key, absent for the
/// user's own credentials, so RustyClaw metadata keeps its shape.
pub(crate) fn owner_key(name: &str) -> String {
    format!("__a206_owner:{name}")
}
/// A random id written when a credential is created and removed when it is
/// deleted, so an edit made against one credential cannot land on another
/// that later took its name.
pub(crate) fn incarnation_key(name: &str) -> String {
    format!("__a206_since:{name}")
}

/// The vault entries holding `value` for credential `name`, each kind under
/// its own suffixes.
pub(crate) fn value_entries(
    name: &str,
    value: &CredentialValue,
) -> Vec<(String, Zeroizing<String>)> {
    let val = val_key(name);
    let mut entries = Vec::new();
    let mut add = |suffix: &str, s: &Secret| {
        entries.push((
            format!("{val}{suffix}"),
            Zeroizing::new(s.expose(str::to_owned)),
        ));
    };
    match value {
        CredentialValue::Single(v) => add("", v),
        CredentialValue::UserPass { username, password } => {
            add("", password);
            add(":user", username);
        }
        CredentialValue::SshKeyPair {
            private_key,
            public_key,
        } => {
            add("", private_key);
            add(":pub", public_key);
        }
        CredentialValue::FormFields(fields) => {
            add(":fields", &Secret::new(exposed_map(fields).to_string()));
        }
        CredentialValue::PaymentCard {
            cardholder,
            number,
            expiry,
            cvv,
            extra,
        } => {
            let card = Card {
                cardholder: cardholder.expose(str::to_owned),
                number: number.expose(str::to_owned),
                expiry: expiry.expose(str::to_owned),
                cvv: cvv.expose(str::to_owned),
            };
            let json = Zeroizing::new(serde_json::to_string(&card).unwrap_or_default());
            add(":card", &Secret::new(json.to_string()));
            if !extra.is_empty() {
                add(":card_extra", &Secret::new(exposed_map(extra).to_string()));
            }
        }
    }
    entries
}

impl Vault {
    /// Whether agents may use credentials at all. Held in the encrypted vault,
    /// off by default, and changeable only by the user through the broker.
    pub fn agent_access(&self) -> Result<bool, Error> {
        Ok(self
            .raw(AGENT_ACCESS_KEY)?
            .is_some_and(|v| v.expose(|v| v == "enabled")))
    }
    pub fn set_agent_access(&mut self, enabled: bool) -> Result<(), Error> {
        self.commit(|inner| {
            if enabled {
                inner.set(AGENT_ACCESS_KEY, "enabled");
            } else {
                crate::forget(inner, AGENT_ACCESS_KEY);
            }
        })
    }

    /// A credential's agent access list (AUTH-080); empty when none was set,
    /// which lets no agent use it.
    pub fn agent_list(&self, name: &str) -> Result<crate::AgentList, Error> {
        self.credential(name)?;
        match self.raw(&agents_key(name))? {
            None => Ok(crate::AgentList::new()),
            Some(json) => json
                .expose(|j| serde_json::from_str(j))
                .map_err(|_| Error::Corrupted),
        }
    }

    /// The agent that owns credential `name`, or `None` when the user does
    /// (AUTH-091).
    pub fn credential_owner(&self, name: &str) -> Result<Option<String>, Error> {
        self.credential(name)?;
        Ok(self
            .raw(&owner_key(name))?
            .map(|id| id.expose(str::to_owned)))
    }

    /// The credentials `agent` owns, by name.
    pub fn owned_by(&self, agent: &str) -> Result<Vec<String>, Error> {
        let mut owned = Vec::new();
        for (name, _) in self.credentials()? {
            if self.credential_owner(&name)?.as_deref() == Some(agent) {
                owned.push(name);
            }
        }
        Ok(owned)
    }

    /// Give credential `name` to `owner`, an agent, or back to the user
    /// (`None`) (AUTH-091). Only the broker calls this, for the user after
    /// step-up. An agent may own at most [`crate::MAX_OWNED_CREDENTIALS`]
    /// (AUTH-094), and its entry on the credential's access list becomes an
    /// enabled `lend`, the use an owner has (AUTH-093), in the same write.
    /// A previous owner's entry stays as it was: the user changes it on the
    /// list.
    pub fn set_credential_owner(&mut self, name: &str, owner: Option<&str>) -> Result<(), Error> {
        let current = self.credential_owner(name)?;
        let key = owner_key(name);
        let Some(agent) = owner else {
            if current.is_some() {
                self.commit(|inner| crate::forget(inner, &key))?;
            }
            return Ok(());
        };
        if !crate::valid_agent_id(agent) {
            return Err(Error::InvalidName);
        }
        if current.as_deref() != Some(agent)
            && self.owned_by(agent)?.len() >= crate::MAX_OWNED_CREDENTIALS
        {
            return Err(Error::TooManyOwned);
        }
        let mut list = self.agent_list(name)?;
        if !list.contains_key(agent) && list.len() >= a206_vault_types::MAX_AGENT_ENTRIES {
            return Err(Error::AgentListFull);
        }
        list.insert(
            agent.to_owned(),
            crate::AgentEntry {
                level: crate::AgentLevel::Lend,
                disabled: None,
            },
        );
        let list_json = serde_json::to_string(&list).map_err(|_| Error::Corrupted)?;
        let agents = agents_key(name);
        self.commit(|inner| {
            inner.set(&key, agent);
            inner.set(&agents, list_json.as_str());
        })
    }

    /// Disable every credential `agent` owns, in one write, because the
    /// agent is being disabled, or deleted (`to_user`), when they also pass
    /// to the user, never deleted, so keys the agent registered with
    /// outside services stay recoverable (AUTH-095). Returns the
    /// credentials it owned; one already disabled stays as it is.
    pub fn disable_owned(&mut self, agent: &str, to_user: bool) -> Result<Vec<String>, Error> {
        let owned = self.owned_by(agent)?;
        let mut writes: Vec<(String, String)> = Vec::new();
        for name in &owned {
            let mut meta = self.credential(name)?;
            if meta.disabled {
                continue;
            }
            meta.disabled = true;
            let json = serde_json::to_string(&meta).map_err(|_| Error::Corrupted)?;
            writes.push((meta_key(name), json));
        }
        if !writes.is_empty() || (to_user && !owned.is_empty()) {
            self.commit(|inner| {
                for (key, json) in &writes {
                    inner.set(key, json.as_str());
                }
                if to_user {
                    for name in &owned {
                        crate::forget(inner, &owner_key(name));
                    }
                }
            })?;
        }
        Ok(owned)
    }

    /// Which credential of this name this is: an id that changes when the
    /// credential is deleted and created again. None for a credential
    /// created before incarnations were recorded; any recreation has one.
    pub fn credential_incarnation(&self, name: &str) -> Result<Option<String>, Error> {
        self.credential(name)?;
        Ok(self
            .raw(&incarnation_key(name))?
            .map(|id| id.expose(str::to_owned)))
    }

    /// Replace a credential's agent access list. Only the broker calls this,
    /// for the user after step-up (AUTH-083).
    /// An agent that loses its `lend` level, or whose entry is disabled,
    /// loses the leases it gave (AUTH-088, AUTH-097), in the same call.
    pub fn set_agent_list(
        &mut self,
        name: &str,
        list: &crate::AgentList,
        now: u64,
    ) -> Result<Vec<crate::Lease>, Error> {
        let before = self.agent_list(name)?;
        let key = agents_key(name);
        let list_json = if list.is_empty() {
            None
        } else {
            Some(Zeroizing::new(
                serde_json::to_string(list).map_err(|_| Error::Corrupted)?,
            ))
        };
        // Losing the level or having the entry disabled both end what it
        // lent (AUTH-088, AUTH-097).
        let lends = |list: &crate::AgentList, agent: &str| {
            list.get(agent)
                .is_some_and(|e| e.level == crate::AgentLevel::Lend && e.disabled.is_none())
        };
        let lost: Vec<&String> = before
            .keys()
            .filter(|agent| lends(&before, agent) && !lends(list, agent))
            .collect();
        let mut leases = self.leases()?;
        let ended = crate::end_where(&mut leases, crate::LeaseEnd::LendRemoved, now, |l| {
            l.terms.credential == name && lost.contains(&&l.lender)
        });
        let leases_json = crate::leases::leases_json(&leases)?;
        // One write: the list and the leases it ends change together.
        self.commit(|inner| {
            match &list_json {
                Some(json) => inner.set(&key, json.as_str()),
                None => crate::forget(inner, &key),
            }
            if !ended.is_empty() {
                crate::leases::write_leases(inner, leases_json.as_deref());
            }
        })?;
        Ok(ended)
    }

    /// Take `agent` off every credential's access list, in one write, because
    /// the agent was deleted: an agent created later with the same id starts
    /// with no access (AUTH-080). The credentials it owned pass to the user,
    /// disabled, never deleted, so keys it registered with outside services
    /// stay recoverable (AUTH-095). Returns how many lists named it, and the
    /// leases it gave or received, which end in the same write.
    pub fn forget_agent(
        &mut self,
        agent: &str,
        now: u64,
    ) -> Result<(usize, Vec<crate::Lease>), Error> {
        let mut writes: Vec<(String, Option<Zeroizing<String>>)> = Vec::new();
        for name in self.owned_by(agent)? {
            let mut meta = self.credential(&name)?;
            meta.disabled = true;
            let json = serde_json::to_string(&meta).map_err(|_| Error::Corrupted)?;
            writes.push((meta_key(&name), Some(Zeroizing::new(json))));
            writes.push((owner_key(&name), None));
        }
        for (name, _) in self.credentials()? {
            let mut list = self.agent_list(&name)?;
            if list.remove(agent).is_none() {
                continue;
            }
            let json = if list.is_empty() {
                None
            } else {
                Some(Zeroizing::new(
                    serde_json::to_string(&list).map_err(|_| Error::Corrupted)?,
                ))
            };
            writes.push((agents_key(&name), json));
        }
        let count = writes
            .iter()
            .filter(|(key, _)| key.starts_with("__a206_agents:"))
            .count();
        let mut leases = self.leases()?;
        let ended = crate::end_where(&mut leases, crate::LeaseEnd::AgentDeleted, now, |l| {
            l.lender == agent || l.terms.recipient == agent
        });
        let leases_json = crate::leases::leases_json(&leases)?;
        if !writes.is_empty() || !ended.is_empty() {
            self.commit(|inner| {
                for (key, json) in &writes {
                    match json {
                        Some(json) => inner.set(key, json.as_str()),
                        None => crate::forget(inner, key),
                    }
                }
                if !ended.is_empty() {
                    crate::leases::write_leases(inner, leases_json.as_deref());
                }
            })?;
        }
        Ok((count, ended))
    }

    /// `manager` switches `agent`'s entries on or off, with `reason`
    /// (AUTH-097): on credential `only`, or on every credential whose list
    /// names the agent. Entries the user disabled stay as they are
    /// (AUTH-098). Disabling ends the leases the agent gave of the changed
    /// credentials, in the same write. Naming a credential whose list does
    /// not name the agent is `NotFound`. The caller checks that `manager`
    /// manages `agent`.
    pub fn switch_agent_entries(
        &mut self,
        agent: &str,
        only: Option<&str>,
        manager: &str,
        enabled: bool,
        reason: &str,
        now: u64,
    ) -> Result<(crate::SwitchOutcome, Vec<crate::Lease>), Error> {
        let names: Vec<String> = match only {
            Some(name) => {
                self.credential(name)?;
                vec![name.to_owned()]
            }
            None => self
                .credentials()?
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
        };
        let mut outcome = crate::SwitchOutcome::default();
        let mut writes: Vec<(String, Zeroizing<String>)> = Vec::new();
        for name in names {
            let mut list = self.agent_list(&name)?;
            let Some(entry) = list.get_mut(agent) else {
                if only.is_some() {
                    return Err(Error::NotFound);
                }
                continue;
            };
            match crate::switch_entry(entry, manager, enabled, reason) {
                crate::Switched::Changed => {}
                crate::Switched::AlreadySo => {
                    outcome.unchanged.push(name);
                    continue;
                }
                crate::Switched::KeptByUser => {
                    outcome.kept_by_user.push(name);
                    continue;
                }
            }
            let json = serde_json::to_string(&list).map_err(|_| Error::Corrupted)?;
            writes.push((agents_key(&name), Zeroizing::new(json)));
            outcome.changed.push(name);
        }
        let mut leases = self.leases()?;
        let ended = if enabled {
            Vec::new()
        } else {
            crate::end_where(&mut leases, crate::LeaseEnd::LendRemoved, now, |l| {
                l.lender == agent && outcome.changed.contains(&l.terms.credential)
            })
        };
        let leases_json = crate::leases::leases_json(&leases)?;
        if !writes.is_empty() {
            // One write: the entries and the leases they end change together.
            self.commit(|inner| {
                for (key, json) in &writes {
                    inner.set(key, json.as_str());
                }
                if !ended.is_empty() {
                    crate::leases::write_leases(inner, leases_json.as_deref());
                }
            })?;
        }
        Ok((outcome, ended))
    }

    /// Whether any credential's access list names `agent`, enabled or not,
    /// it owns a credential, or an open lease was given by or to it.
    pub fn agent_named(&self, agent: &str, now: u64) -> Result<bool, Error> {
        for (name, _) in self.credentials()? {
            if self.agent_list(&name)?.contains_key(agent)
                || self.credential_owner(&name)?.as_deref() == Some(agent)
            {
                return Ok(true);
            }
        }
        Ok(self
            .leases()?
            .iter()
            .any(|l| l.is_open(now) && (l.lender == agent || l.terms.recipient == agent)))
    }

    /// The credentials `agent` may use or lend at `now` (AUTH-084), by name,
    /// kind and destinations, and whether more were left out.
    pub fn agent_credentials(
        &self,
        agent: &str,
        now: u64,
    ) -> Result<(Vec<crate::AgentCredential>, bool), Error> {
        let access = self.agent_access()?;
        if !access {
            return Ok((Vec::new(), false));
        }
        let mut credentials = Vec::new();
        for (name, meta) in self.credentials()? {
            let list = self.agent_list(&name)?;
            let owner = self.credential_owner(&name)?;
            credentials.push((name, meta, list, owner));
        }
        let leases = self.leases()?;
        Ok(a206_vault_types::agent_view(
            access,
            credentials
                .iter()
                .map(|(n, m, l, o)| (n.as_str(), m, l, o.as_deref())),
            &leases,
            agent,
            now,
        ))
    }

    /// Refuse unless credential `name` is bound to `origin`, for a use
    /// through a session the gateway holds, whose value the broker already
    /// gave out when the session opened.
    pub fn check_destination(&self, name: &str, origin: &str) -> Result<(), Error> {
        if !self
            .credential(name)?
            .destinations
            .iter()
            .any(|d| d == origin)
        {
            return Err(crate::Denial::DestinationNotBound.into());
        }
        Ok(())
    }

    /// Store or replace a typed credential. Stale values from a previous kind
    /// are removed in the same atomic write.
    pub fn put_credential(
        &mut self,
        name: &str,
        meta: &CredentialMeta,
        value: CredentialValue,
    ) -> Result<(), Error> {
        if reserved_credential_name(name) {
            return Err(Error::InvalidName);
        }
        if !value.fits(meta.kind) {
            return Err(Error::KindMismatch);
        }
        let meta_json = serde_json::to_string(meta).map_err(|_| Error::Corrupted)?;
        let mut entries: Vec<(String, Zeroizing<String>)> =
            vec![(meta_key(name), Zeroizing::new(meta_json))];
        // A new credential gets a new incarnation; replacing one keeps it.
        if !self.has_raw(&meta_key(name))? {
            entries.push((
                incarnation_key(name),
                Zeroizing::new(uuid::Uuid::new_v4().to_string()),
            ));
        }
        entries.extend(value_entries(name, &value));
        let stale = self.value_keys(name)?;
        let made = crate::owned::made_key(name);
        let stored = crate::owned::stored_key(name);
        self.commit(|inner| {
            for key in stale {
                crate::forget(inner, &key);
            }
            // A value put here is no longer one the broker generated, so
            // rotating it is refused.
            crate::forget(inner, &made);
            crate::forget(inner, &stored);
            for (key, value) in &entries {
                inner.set(key, value.as_str());
            }
        })
    }

    /// Metadata for every typed credential, without values.
    pub fn credentials(&self) -> Result<Vec<(String, CredentialMeta)>, Error> {
        let names: Vec<String> = self
            .manager()?
            .keys()
            .filter_map(|k| k.strip_prefix("cred:").map(str::to_owned))
            .collect();
        names
            .into_iter()
            .map(|name| self.credential(&name).map(|meta| (name, meta)))
            .collect()
    }

    pub fn credential(&self, name: &str) -> Result<CredentialMeta, Error> {
        let json = self.raw(&meta_key(name))?.ok_or(Error::NotFound)?;
        json.expose(|j| serde_json::from_str::<CredentialMeta>(j))
            .map_err(|_| Error::Corrupted)
    }

    pub fn update_credential(
        &mut self,
        name: &str,
        change: impl FnOnce(&mut CredentialMeta),
    ) -> Result<(), Error> {
        let mut meta = self.credential(name)?;
        let kind = meta.kind;
        change(&mut meta);
        // Each kind has its own value layout; changing it here would strand the
        // stored value. A new kind needs a new value through `put_credential`.
        if meta.kind != kind {
            return Err(Error::KindMismatch);
        }
        let json = serde_json::to_string(&meta).map_err(|_| Error::Corrupted)?;
        let key = meta_key(name);
        self.commit(|inner| inner.set(&key, json.as_str()))
    }

    pub fn delete_credential(&mut self, name: &str) -> Result<(), Error> {
        self.credential(name)?;
        let mut keys = self.value_keys(name)?;
        keys.push(meta_key(name));
        // Its access list goes with it, so a later credential of the same
        // name starts with none (AUTH-080).
        keys.push(agents_key(name));
        keys.push(owner_key(name));
        keys.push(incarnation_key(name));
        keys.push(crate::owned::made_key(name));
        keys.push(crate::owned::stored_key(name));
        // So do its leases, live or ended, in the same write.
        let mut leases = self.leases()?;
        leases.retain(|l| l.terms.credential != name);
        let leases_json = crate::leases::leases_json(&leases)?;
        self.commit(|inner| {
            for key in keys {
                crate::forget(inner, &key);
            }
            crate::leases::write_leases(inner, leases_json.as_deref());
        })
    }

    /// Convert a raw entry written before typed credentials existed into a
    /// single-value typed credential, in one atomic write. The raw entry is
    /// removed; a typed credential of the same name must not already exist.
    pub fn adopt_raw(
        &mut self,
        legacy: &str,
        name: &str,
        meta: &CredentialMeta,
    ) -> Result<(), Error> {
        // Only entries `names` lists are legacy; internal keys such as the
        // TOTP seed and typed records are never adoptable.
        if reserved(legacy) || reserved_credential_name(name) {
            return Err(Error::InvalidName);
        }
        if !matches!(
            meta.kind,
            CredentialKind::ApiKey
                | CredentialKind::HttpPasskey
                | CredentialKind::Token
                | CredentialKind::SecureNote
                | CredentialKind::Other
        ) {
            return Err(Error::KindMismatch);
        }
        let value = self.raw(legacy)?.ok_or(Error::NotFound)?;
        if self.has_raw(&meta_key(name))? || (name != legacy && self.has_raw(name)?) {
            return Err(Error::InvalidName);
        }
        let meta_json = serde_json::to_string(meta).map_err(|_| Error::Corrupted)?;
        let (meta_k, val_k) = (meta_key(name), val_key(name));
        let (since_k, since) = (incarnation_key(name), uuid::Uuid::new_v4().to_string());
        value.expose(|v| {
            self.commit(|inner| {
                inner.set(&meta_k, meta_json.as_str());
                inner.set(&val_k, v);
                inner.set(&since_k, since.as_str());
                crate::forget(inner, legacy);
            })
        })
    }

    /// Agent-initiated use, decided by the vault-held switch and the
    /// credential's policy. The value reaches only the broker-side closure.
    pub fn use_credential<T>(
        &self,
        name: &str,
        ctx: &AccessContext,
        use_value: impl FnOnce(&CredentialValue) -> T,
    ) -> Result<T, Error> {
        let meta = self.credential(name)?;
        meta.authorize(self.agent_access()?, ctx)?;
        Ok(use_value(&self.load_value(name, meta.kind)?))
    }

    /// Broker-performed use for a user-configured service (for example a model
    /// provider). The value never leaves the broker: the closure must attach
    /// it to a request for `origin`. Agent policy does not apply because no
    /// agent receives the value; the user's destination binding does.
    pub fn use_for_destination<T>(
        &self,
        name: &str,
        origin: &str,
        use_value: impl FnOnce(&Secret) -> T,
    ) -> Result<T, Error> {
        let meta = self.credential(name)?;
        if meta.disabled {
            return Err(crate::Denial::Disabled.into());
        }
        if !matches!(meta.kind, CredentialKind::ApiKey | CredentialKind::Token) {
            return Err(crate::Denial::UnsupportedKind.into());
        }
        if !meta.destinations.iter().any(|d| d == origin) {
            return Err(crate::Denial::DestinationNotBound.into());
        }
        match self.load_value(name, meta.kind)? {
            CredentialValue::Single(value) => Ok(use_value(&value)),
            _ => Err(Error::Corrupted),
        }
    }

    /// User-initiated reveal from the trusted surface. Requires an active
    /// step-up window; disabled credentials remain viewable by their owner.
    pub fn reveal_credential<T>(
        &self,
        name: &str,
        step_up: &StepUpWindow,
        now: Instant,
        use_value: impl FnOnce(&CredentialValue) -> T,
    ) -> Result<T, Error> {
        if !step_up.is_active(now, self.generation()) {
            return Err(crate::Denial::AuthenticationRequired.into());
        }
        let meta = self.credential(name)?;
        Ok(use_value(&self.load_value(name, meta.kind)?))
    }

    pub(crate) fn value_keys(&self, name: &str) -> Result<Vec<String>, Error> {
        let val = val_key(name);
        let suffixed = format!("{val}:");
        Ok(self
            .manager()?
            .keys()
            .filter(|k| {
                *k == val
                    || k.strip_prefix(&suffixed).is_some_and(|s| {
                        ["user", "pub", "fields", "card", "card_extra"].contains(&s)
                    })
            })
            .map(str::to_owned)
            .collect())
    }

    pub(crate) fn load_value(
        &self,
        name: &str,
        kind: CredentialKind,
    ) -> Result<CredentialValue, Error> {
        let val = val_key(name);
        // Metadata without its value is a damaged record, never an empty secret.
        let get = |suffix: &str| -> Result<Secret, Error> {
            self.raw(&format!("{val}{suffix}"))?.ok_or(Error::Corrupted)
        };
        Ok(match kind {
            CredentialKind::UsernamePassword => CredentialValue::UserPass {
                username: get(":user")?,
                password: get("")?,
            },
            CredentialKind::SshKey => CredentialValue::SshKeyPair {
                private_key: get("")?,
                // RustyClaw's generic store wrote SSH keys without `:pub`; the
                // public half is not secret and may legitimately be absent.
                public_key: self
                    .raw(&format!("{val}:pub"))?
                    .unwrap_or_else(|| Secret::new(String::new())),
            },
            CredentialKind::FormAutofill => {
                CredentialValue::FormFields(secret_map(&get(":fields")?)?)
            }
            CredentialKind::PaymentMethod => {
                let mut card: Card = get(":card")?
                    .expose(|j| serde_json::from_str::<Card>(j))
                    .map_err(|_| Error::Corrupted)?;
                let extra = match self.raw(&format!("{val}:card_extra"))? {
                    Some(json) => secret_map(&json)?,
                    None => BTreeMap::new(),
                };
                let take = |s: &mut String| Secret::new(std::mem::take(s));
                CredentialValue::PaymentCard {
                    cardholder: take(&mut card.cardholder),
                    number: take(&mut card.number),
                    expiry: take(&mut card.expiry),
                    cvv: take(&mut card.cvv),
                    extra,
                }
            }
            _ => CredentialValue::Single(get("")?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccessPolicy, Denial, tests::unlocked};

    fn random() -> String {
        uuid::Uuid::new_v4().to_string()
    }
    fn meta(kind: CredentialKind, policy: AccessPolicy) -> CredentialMeta {
        CredentialMeta {
            label: random(),
            kind,
            policy,
            description: None,
            disabled: false,
            destinations: vec![],
        }
    }
    fn single(ctx: &AccessContext, vault: &Vault, name: &str) -> Result<String, Error> {
        vault.use_credential(name, ctx, |v| match v {
            CredentialValue::Single(s) => s.expose(str::to_owned),
            _ => panic!("wrong shape"),
        })
    }

    #[test]
    fn agent_use_follows_switch_policy_and_disabled_state() {
        let (_dir, mut vault, password) = unlocked();
        let name = random();
        let value = random();
        vault
            .put_credential(
                &name,
                &meta(CredentialKind::ApiKey, AccessPolicy::WithApproval),
                CredentialValue::Single(Secret::new(value.clone())),
            )
            .unwrap();
        let approved = AccessContext {
            user_approved: true,
            ..Default::default()
        };
        assert!(matches!(
            single(&approved, &vault, &name),
            Err(Error::Denied(Denial::AgentAccessDisabled))
        ));
        vault.set_agent_access(true).unwrap();
        assert!(matches!(
            single(&AccessContext::default(), &vault, &name),
            Err(Error::Denied(Denial::ApprovalRequired))
        ));
        assert_eq!(single(&approved, &vault, &name).unwrap(), value);
        vault
            .update_credential(&name, |m| m.disabled = true)
            .unwrap();
        assert!(matches!(
            single(&approved, &vault, &name),
            Err(Error::Denied(Denial::Disabled))
        ));
        // State persists in the encrypted file, not in memory or config.
        vault.lock();
        vault.unlock(&password).unwrap();
        assert!(vault.agent_access().unwrap());
        assert!(vault.credential(&name).unwrap().disabled);
        assert_eq!(vault.names().unwrap(), Vec::<String>::new());
        assert_eq!(vault.credentials().unwrap().len(), 1);
    }

    #[test]
    fn access_lists_persist_encrypted_and_go_with_their_credential() {
        let (_dir, mut vault, password) = unlocked();
        let name = random();
        let put = |vault: &mut Vault| {
            vault
                .put_credential(
                    &name,
                    &meta(CredentialKind::ApiKey, AccessPolicy::Always),
                    CredentialValue::Single(Secret::new(random())),
                )
                .unwrap();
        };
        // No list for a credential that does not exist.
        assert!(matches!(vault.agent_list(&name), Err(Error::NotFound)));
        assert!(matches!(
            vault.set_agent_list(&name, &crate::AgentList::new(), 0),
            Err(Error::NotFound)
        ));
        put(&mut vault);
        assert!(vault.agent_list(&name).unwrap().is_empty());
        let list = crate::AgentList::from([(
            "writer".to_owned(),
            crate::AgentEntry {
                level: crate::AgentLevel::Lend,
                disabled: Some(crate::EntryDisabler::User),
            },
        )]);
        vault.set_agent_list(&name, &list, 0).unwrap();
        vault.lock();
        vault.unlock(&password).unwrap();
        assert_eq!(vault.agent_list(&name).unwrap(), list);
        // The list is internal state: it is neither a legacy entry nor
        // reachable as a raw name.
        assert_eq!(vault.names().unwrap(), Vec::<String>::new());
        // Deleting the credential deletes its list; a new credential of the
        // same name starts with none.
        vault.delete_credential(&name).unwrap();
        put(&mut vault);
        assert!(vault.agent_list(&name).unwrap().is_empty());
        vault.set_agent_list(&name, &list, 0).unwrap();
        vault
            .set_agent_list(&name, &crate::AgentList::new(), 0)
            .unwrap();
        assert!(vault.agent_list(&name).unwrap().is_empty());
    }

    #[test]
    fn an_agent_uses_a_credential_only_when_switched_on_enabled_and_listed() {
        let (_dir, mut vault, _) = unlocked();
        let name = random();
        vault
            .put_credential(
                &name,
                &meta(CredentialKind::ApiKey, AccessPolicy::Always),
                CredentialValue::Single(Secret::new(random())),
            )
            .unwrap();
        let denied = |vault: &mut Vault, agent: &str| match vault.check_agent_use(
            &name,
            agent,
            None,
            "https://example.test",
            0,
        ) {
            Err(Error::Denied(d)) => Some(d),
            Ok(_) => None,
            Err(other) => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            denied(&mut vault, "writer"),
            Some(Denial::AgentAccessDisabled)
        );
        vault.set_agent_access(true).unwrap();
        assert_eq!(denied(&mut vault, "writer"), Some(Denial::AgentNotListed));
        let entry = |level, disabled| crate::AgentEntry { level, disabled };
        let list = crate::AgentList::from([
            ("writer".to_owned(), entry(crate::AgentLevel::Use, None)),
            ("lender".to_owned(), entry(crate::AgentLevel::Lend, None)),
            ("leaser".to_owned(), entry(crate::AgentLevel::Lease, None)),
            (
                "paused".to_owned(),
                entry(crate::AgentLevel::Use, Some(crate::EntryDisabler::User)),
            ),
        ]);
        vault.set_agent_list(&name, &list, 0).unwrap();
        assert_eq!(denied(&mut vault, "writer"), None);
        assert_eq!(denied(&mut vault, "lender"), None);
        assert_eq!(denied(&mut vault, "leaser"), Some(Denial::LeaseRequired));
        assert_eq!(
            denied(&mut vault, "paused"),
            Some(Denial::AgentEntryDisabled)
        );
        assert_eq!(denied(&mut vault, "stranger"), Some(Denial::AgentNotListed));
        // The credential's own policy still applies: an agent's use carries
        // no approval, so a credential that needs one refuses it.
        vault
            .update_credential(&name, |m| m.policy = AccessPolicy::WithApproval)
            .unwrap();
        assert_eq!(denied(&mut vault, "writer"), Some(Denial::ApprovalRequired));
        vault
            .update_credential(&name, |m| m.policy = AccessPolicy::Always)
            .unwrap();
        vault
            .update_credential(&name, |m| m.disabled = true)
            .unwrap();
        assert_eq!(denied(&mut vault, "writer"), Some(Denial::Disabled));
        assert!(matches!(
            vault.check_agent_use(&random(), "writer", None, "https://example.test", 0),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn leases_are_kept_encrypted_counted_and_end_with_their_lender_or_credential() {
        let (_dir, mut vault, password) = unlocked();
        let name = random();
        let api = "https://api.example.test".to_owned();
        vault
            .put_credential(
                &name,
                &CredentialMeta {
                    destinations: vec![api.clone()],
                    ..meta(CredentialKind::ApiKey, AccessPolicy::Always)
                },
                CredentialValue::Single(Secret::new(random())),
            )
            .unwrap();
        let entry = |level| crate::AgentEntry {
            level,
            disabled: None,
        };
        let list = crate::AgentList::from([
            ("lender".to_owned(), entry(crate::AgentLevel::Lend)),
            ("leaser".to_owned(), entry(crate::AgentLevel::Lease)),
        ]);
        vault.set_agent_list(&name, &list, 0).unwrap();
        let ticket = uuid::Uuid::new_v4();
        let now = 1_000;
        let terms = crate::LeaseTerms {
            credential: name.clone(),
            recipient: "leaser".to_owned(),
            ticket,
            destinations: vec![api.clone()],
            expires_at: now + 600,
            max_uses: Some(1),
            business_case: "deploy the ticket's fix".to_owned(),
        };
        // Lending is an agent use too: the switch must be on.
        assert!(matches!(
            vault.lend("lender", terms.clone(), uuid::Uuid::new_v4(), now),
            Err(Error::Denied(Denial::AgentAccessDisabled))
        ));
        vault.set_agent_access(true).unwrap();
        let lease = vault
            .lend("lender", terms.clone(), uuid::Uuid::new_v4(), now)
            .unwrap();
        assert_eq!(lease.state, crate::LeaseState::Live);
        vault.lock();
        vault.unlock(&password).unwrap();
        assert_eq!(vault.leases().unwrap(), vec![lease.clone()]);
        assert_eq!(vault.names().unwrap(), Vec::<String>::new());
        // A use at a destination the user unbound since is refused without
        // spending the lease.
        let bound = vault.credential(&name).unwrap().destinations;
        vault
            .update_credential(&name, |m| m.destinations.clear())
            .unwrap();
        assert!(matches!(
            vault.check_agent_use(&name, "leaser", Some(ticket), &api, now),
            Err(Error::Denied(Denial::DestinationNotBound))
        ));
        assert_eq!(vault.leases().unwrap()[0].uses, 0);
        vault
            .update_credential(&name, |m| m.destinations = bound.clone())
            .unwrap();
        // One use allowed, and the count survives a lock.
        let used = vault
            .check_agent_use(&name, "leaser", Some(ticket), &api, now)
            .unwrap();
        // The use names the lease it relied on, for the record.
        assert_eq!(used.map(|l| (l.id, l.uses)), Some((lease.id, 1)));
        // Spent, it ages from its last use, not from its expiry.
        assert_eq!(vault.leases().unwrap()[0].spent_at, Some(now));
        assert_eq!(vault.listed_leases(now).unwrap().len(), 1);
        let aged = now + a206_vault_types::KEEP_ENDED_SECS + 1;
        assert!(vault.listed_leases(aged).unwrap().is_empty());
        vault.lock();
        vault.unlock(&password).unwrap();
        assert!(matches!(
            vault.check_agent_use(&name, "leaser", Some(ticket), &api, now),
            Err(Error::Denied(Denial::LeaseRequired))
        ));
        // Disabling the lender's entry ends what it lent, though its level
        // stays `lend`.
        let first = vault
            .lend("lender", terms.clone(), uuid::Uuid::new_v4(), now)
            .unwrap();
        let mut paused = list.clone();
        paused.get_mut("lender").unwrap().disabled = Some(crate::EntryDisabler::User);
        vault.set_agent_list(&name, &paused, now).unwrap();
        let ended = vault.leases().unwrap();
        let first = ended.iter().find(|l| l.id == first.id).unwrap();
        assert_eq!(
            first.state,
            crate::LeaseState::Revoked {
                by: crate::LeaseEnd::LendRemoved,
                at: now
            }
        );
        vault.set_agent_list(&name, &list, now).unwrap();
        // Taking away the lender's `lend` ends what it lent.
        let second = vault
            .lend("lender", terms.clone(), uuid::Uuid::new_v4(), now)
            .unwrap();
        let demoted = crate::AgentList::from([
            ("lender".to_owned(), entry(crate::AgentLevel::Use)),
            ("leaser".to_owned(), entry(crate::AgentLevel::Lease)),
        ]);
        vault.set_agent_list(&name, &demoted, now).unwrap();
        let ended = vault.leases().unwrap();
        let second = ended.iter().find(|l| l.id == second.id).unwrap();
        assert_eq!(
            second.state,
            crate::LeaseState::Revoked {
                by: crate::LeaseEnd::LendRemoved,
                at: now
            }
        );
        // A withdrawn lend's lease ends, once.
        vault.set_agent_list(&name, &list, now).unwrap();
        let third = vault
            .lend("lender", terms.clone(), uuid::Uuid::new_v4(), now)
            .unwrap();
        let withdrawn = vault.withdraw_lease(third.id, now).unwrap();
        assert_eq!(
            withdrawn
                .iter()
                .map(|l| (l.id, l.state))
                .collect::<Vec<_>>(),
            vec![(
                third.id,
                crate::LeaseState::Revoked {
                    by: crate::LeaseEnd::Withdrawn,
                    at: now
                }
            )]
        );
        assert!(vault.withdraw_lease(third.id, now).unwrap().is_empty());
        // Deleting the credential deletes its leases.
        vault.delete_credential(&name).unwrap();
        assert!(vault.leases().unwrap().is_empty());
    }

    #[test]
    fn a_deleted_agent_is_taken_off_every_list_in_one_write() {
        let (_dir, mut vault, password) = unlocked();
        let entry = |level| crate::AgentEntry {
            level,
            disabled: None,
        };
        let names: Vec<String> = (0..3).map(|_| random()).collect();
        for (i, name) in names.iter().enumerate() {
            vault
                .put_credential(
                    name,
                    &meta(CredentialKind::ApiKey, AccessPolicy::Always),
                    CredentialValue::Single(Secret::new(random())),
                )
                .unwrap();
            let mut list =
                crate::AgentList::from([("gone".to_owned(), entry(crate::AgentLevel::Lend))]);
            // The first credential lists only the deleted agent.
            if i > 0 {
                list.insert("kept".to_owned(), entry(crate::AgentLevel::Use));
            }
            vault.set_agent_list(name, &list, 0).unwrap();
        }
        assert!(vault.agent_named("gone", 0).unwrap());
        assert!(!vault.agent_named(&random(), 0).unwrap());
        assert_eq!(vault.forget_agent("gone", 0).unwrap().0, 3);
        assert_eq!(vault.forget_agent("gone", 0).unwrap().0, 0);
        assert!(!vault.agent_named("gone", 0).unwrap());
        assert!(vault.agent_named("kept", 0).unwrap());
        vault.lock();
        vault.unlock(&password).unwrap();
        assert!(vault.agent_list(&names[0]).unwrap().is_empty());
        for name in &names[1..] {
            let list = vault.agent_list(name).unwrap();
            assert_eq!(list.keys().collect::<Vec<_>>(), ["kept"]);
        }
    }

    #[test]
    fn an_owning_agent_lends_its_credentials_until_it_goes_then_the_user_has_them() {
        let (_dir, mut vault, password) = unlocked();
        vault.set_agent_access(true).unwrap();
        let owner = "keeper";
        let put = |vault: &mut Vault| {
            let name = random();
            vault
                .put_credential(
                    &name,
                    &meta(CredentialKind::ApiKey, AccessPolicy::Always),
                    CredentialValue::Single(Secret::new(random())),
                )
                .unwrap();
            name
        };
        let name = put(&mut vault);
        assert_eq!(vault.credential_owner(&name).unwrap(), None);
        // A disabled entry the user set before is replaced: owning means
        // using and lending (AUTH-093).
        let off = crate::AgentList::from([(
            owner.to_owned(),
            crate::AgentEntry {
                level: crate::AgentLevel::Use,
                disabled: Some(crate::EntryDisabler::User),
            },
        )]);
        vault.set_agent_list(&name, &off, 0).unwrap();
        vault.set_credential_owner(&name, Some(owner)).unwrap();
        assert_eq!(
            vault.credential_owner(&name).unwrap().as_deref(),
            Some(owner)
        );
        assert_eq!(
            crate::agent_may_use(&vault.agent_list(&name).unwrap(), owner),
            Ok(crate::AgentLevel::Lend)
        );
        assert_eq!(vault.owned_by(owner).unwrap(), std::slice::from_ref(&name));
        assert!(vault.agent_named(owner, 0).unwrap());
        let (view, _) = vault.agent_credentials(owner, 0).unwrap();
        assert!(view.iter().any(|c| c.name == name && c.owned));
        assert_eq!(
            vault
                .set_credential_owner(&name, Some("Not An Id"))
                .unwrap_err()
                .to_string(),
            Error::InvalidName.to_string()
        );

        // At most 32 each (AUTH-094); giving one it already owns is fine.
        let mut owned = vec![name.clone()];
        while owned.len() < crate::MAX_OWNED_CREDENTIALS {
            let next = put(&mut vault);
            vault.set_credential_owner(&next, Some(owner)).unwrap();
            owned.push(next);
        }
        let extra = put(&mut vault);
        assert!(matches!(
            vault.set_credential_owner(&extra, Some(owner)),
            Err(Error::TooManyOwned)
        ));
        vault.set_credential_owner(&name, Some(owner)).unwrap();
        assert_eq!(vault.credential_owner(&extra).unwrap(), None);

        // Disabling the agent disables what it owns, and nothing else.
        let mut changed = vault.disable_owned(owner, false).unwrap();
        changed.sort();
        owned.sort();
        assert_eq!(changed, owned);
        assert_eq!(
            vault.credential_owner(&name).unwrap().as_deref(),
            Some(owner)
        );
        assert!(!vault.credential(&extra).unwrap().disabled);
        // Its owner still sees it, though it cannot use it.
        let (view, _) = vault.agent_credentials(owner, 0).unwrap();
        let seen = view.iter().find(|c| c.name == name).unwrap();
        assert!(seen.owned && seen.level.is_none());

        // Forgetting the deleted agent gives the user what it owned,
        // disabled, never deleted (AUTH-095).
        vault
            .update_credential(&name, |m| m.disabled = false)
            .unwrap();
        vault.forget_agent(owner, 0).unwrap();
        vault.lock();
        vault.unlock(&password).unwrap();
        for name in &owned {
            assert_eq!(vault.credential_owner(name).unwrap(), None);
            assert!(vault.credential(name).unwrap().disabled);
            assert!(vault.agent_list(name).unwrap().is_empty());
        }
        assert!(vault.owned_by(owner).unwrap().is_empty());
        assert!(!vault.agent_named(owner, 0).unwrap());

        // Deleting an agent gives the user what it owns, disabled.
        let later = put(&mut vault);
        vault.set_credential_owner(&later, Some("leaving")).unwrap();
        assert_eq!(
            vault.disable_owned("leaving", true).unwrap(),
            std::slice::from_ref(&later)
        );
        assert_eq!(vault.credential_owner(&later).unwrap(), None);
        assert!(vault.credential(&later).unwrap().disabled);
        assert!(vault.disable_owned("leaving", true).unwrap().is_empty());

        // A deleted credential's owner goes with it.
        let gone = put(&mut vault);
        vault.set_credential_owner(&gone, Some("other")).unwrap();
        vault.delete_credential(&gone).unwrap();
        let again = vault.put_credential(
            &gone,
            &meta(CredentialKind::ApiKey, AccessPolicy::Always),
            CredentialValue::Single(Secret::new(random())),
        );
        again.unwrap();
        assert_eq!(vault.credential_owner(&gone).unwrap(), None);
        // Giving it back to the user keeps the list as the user left it.
        vault.set_credential_owner(&gone, Some("other")).unwrap();
        vault.set_credential_owner(&gone, None).unwrap();
        assert_eq!(vault.credential_owner(&gone).unwrap(), None);
        assert!(vault.agent_list(&gone).unwrap().contains_key("other"));
    }

    #[test]
    fn a_manager_switches_its_agents_entries_and_the_user_wins() {
        let (_dir, mut vault, password) = unlocked();
        vault.set_agent_access(true).unwrap();
        let api = "https://api.example.test".to_owned();
        let entry = |level, disabled| crate::AgentEntry { level, disabled };
        let names: Vec<String> = (0..4).map(|_| random()).collect();
        for (i, name) in names.iter().enumerate() {
            vault
                .put_credential(
                    name,
                    &CredentialMeta {
                        destinations: vec![api.clone()],
                        ..meta(CredentialKind::ApiKey, AccessPolicy::Always)
                    },
                    CredentialValue::Single(Secret::new(random())),
                )
                .unwrap();
            let coder = match i {
                // The user disabled this one; no manager re-enables it.
                1 => Some(entry(
                    crate::AgentLevel::Lend,
                    Some(crate::EntryDisabler::User),
                )),
                // This one does not list the coder at all.
                3 => None,
                _ => Some(entry(crate::AgentLevel::Lend, None)),
            };
            let mut list =
                crate::AgentList::from([("other".to_owned(), entry(crate::AgentLevel::Use, None))]);
            if let Some(coder) = coder {
                list.insert("coder".to_owned(), coder);
            }
            vault.set_agent_list(name, &list, 0).unwrap();
        }
        let now = 1_000;
        let lent = vault
            .lend(
                "coder",
                crate::LeaseTerms {
                    credential: names[0].clone(),
                    recipient: "other".to_owned(),
                    ticket: uuid::Uuid::new_v4(),
                    destinations: vec![api.clone()],
                    expires_at: now + 600,
                    max_uses: None,
                    business_case: "check the deploy".to_owned(),
                },
                uuid::Uuid::new_v4(),
                now,
            )
            .unwrap();
        // Off everywhere the coder is listed, except where the user decided.
        let (outcome, ended) = vault
            .switch_agent_entries("coder", None, "lead", false, "ticket paused", now)
            .unwrap();
        let mut changed = vec![names[0].clone(), names[2].clone()];
        changed.sort();
        let mut got = outcome.changed.clone();
        got.sort();
        assert_eq!(got, changed);
        assert_eq!(outcome.kept_by_user, std::slice::from_ref(&names[1]));
        assert!(outcome.unchanged.is_empty());
        // What the coder lent of a switched credential ends in the same write.
        assert_eq!(ended.iter().map(|l| l.id).collect::<Vec<_>>(), [lent.id]);
        vault.lock();
        vault.unlock(&password).unwrap();
        assert!(matches!(
            vault.check_agent_use(&names[0], "coder", None, &api, now),
            Err(Error::Denied(Denial::AgentEntryDisabled))
        ));
        let list = vault.agent_list(&names[0]).unwrap();
        assert_eq!(
            list["coder"].disabled,
            Some(crate::EntryDisabler::Manager {
                agent: "lead".into(),
                reason: "ticket paused".into()
            })
        );
        // Others' entries and levels are untouched.
        assert_eq!(list["coder"].level, crate::AgentLevel::Lend);
        assert_eq!(list["other"].disabled, None);
        // Back on, one credential at a time; the user's stays off.
        let (outcome, ended) = vault
            .switch_agent_entries("coder", Some(&names[0]), "lead", true, "resumed", now)
            .unwrap();
        assert_eq!(outcome.changed, std::slice::from_ref(&names[0]));
        assert!(ended.is_empty());
        assert!(
            vault
                .check_agent_use(&names[0], "coder", None, &api, now)
                .is_ok()
        );
        let (outcome, _) = vault
            .switch_agent_entries("coder", Some(&names[1]), "lead", true, "resumed", now)
            .unwrap();
        assert_eq!(outcome.kept_by_user, std::slice::from_ref(&names[1]));
        // A credential whose list does not name the agent cannot be switched.
        assert!(matches!(
            vault.switch_agent_entries("coder", Some(&names[3]), "lead", false, "x", now),
            Err(Error::NotFound)
        ));
        assert!(!vault.agent_list(&names[3]).unwrap().contains_key("coder"));
    }

    #[test]
    fn every_kind_round_trips_and_replacing_drops_stale_values() {
        let (dir, mut vault, _) = unlocked();
        vault.set_agent_access(true).unwrap();
        let ctx = AccessContext {
            user_approved: true,
            ..Default::default()
        };
        let name = random();
        let (user, pass, field) = (random(), random(), random());
        vault
            .put_credential(
                &name,
                &meta(CredentialKind::UsernamePassword, AccessPolicy::WithApproval),
                CredentialValue::UserPass {
                    username: Secret::new(user.clone()),
                    password: Secret::new(pass.clone()),
                },
            )
            .unwrap();
        let got = vault
            .use_credential(&name, &ctx, |v| match v {
                CredentialValue::UserPass { username, password } => (
                    username.expose(str::to_owned),
                    password.expose(str::to_owned),
                ),
                _ => panic!("wrong shape"),
            })
            .unwrap();
        assert_eq!(got, (user.clone(), pass.clone()));
        let fields = BTreeMap::from([(random(), Secret::new(field.clone()))]);
        vault
            .put_credential(
                &name,
                &meta(CredentialKind::FormAutofill, AccessPolicy::WithApproval),
                CredentialValue::FormFields(fields),
            )
            .unwrap();
        let got = vault
            .use_credential(&name, &ctx, |v| match v {
                CredentialValue::FormFields(f) => f
                    .values()
                    .map(|s| s.expose(str::to_owned))
                    .collect::<Vec<_>>(),
                _ => panic!("wrong shape"),
            })
            .unwrap();
        assert_eq!(got, vec![field.clone()]);
        assert!(!vault.has_raw(&format!("val:{name}:user")).unwrap());
        assert!(!vault.has_raw(&format!("val:{name}")).unwrap());
        let card_name = random();
        let cvv = random();
        vault
            .put_credential(
                &card_name,
                &meta(CredentialKind::PaymentMethod, AccessPolicy::WithApproval),
                CredentialValue::PaymentCard {
                    cardholder: Secret::new(random()),
                    number: Secret::new(random()),
                    expiry: Secret::new(random()),
                    cvv: Secret::new(cvv.clone()),
                    extra: BTreeMap::new(),
                },
            )
            .unwrap();
        let got = vault
            .use_credential(&card_name, &ctx, |v| match v {
                CredentialValue::PaymentCard { cvv, .. } => cvv.expose(str::to_owned),
                _ => panic!("wrong shape"),
            })
            .unwrap();
        assert_eq!(got, cvv);
        let file = std::fs::read_to_string(dir.path().join("vault.json")).unwrap();
        for plain in [&user, &pass, &field, &cvv] {
            assert!(!file.contains(plain.as_str()));
        }
        vault.delete_credential(&name).unwrap();
        assert!(matches!(vault.credential(&name), Err(Error::NotFound)));
        assert!(!vault.has_raw(&format!("val:{name}:fields")).unwrap());
    }

    #[test]
    fn missing_values_are_corruption_and_kinds_cannot_change_in_place() {
        let (_dir, mut vault, _) = unlocked();
        vault.set_agent_access(true).unwrap();
        let name = random();
        vault
            .put_credential(
                &name,
                &meta(CredentialKind::ApiKey, AccessPolicy::Always),
                CredentialValue::Single(Secret::new(random())),
            )
            .unwrap();
        assert!(matches!(
            vault.update_credential(&name, |m| m.kind = CredentialKind::UsernamePassword),
            Err(Error::KindMismatch)
        ));
        assert_eq!(
            vault.credential(&name).unwrap().kind,
            CredentialKind::ApiKey
        );
        // An imported record whose value key is missing must not read as "".
        vault
            .commit(|inner| {
                crate::forget(inner, &format!("val:{name}"));
            })
            .unwrap();
        assert!(matches!(
            vault.use_credential(&name, &AccessContext::default(), |_| ()),
            Err(Error::Corrupted)
        ));
        let login = random();
        vault
            .put_credential(
                &login,
                &meta(CredentialKind::UsernamePassword, AccessPolicy::Always),
                CredentialValue::UserPass {
                    username: Secret::new(random()),
                    password: Secret::new(random()),
                },
            )
            .unwrap();
        vault
            .commit(|inner| {
                crate::forget(inner, &format!("val:{login}:user"));
            })
            .unwrap();
        assert!(matches!(
            vault.use_credential(&login, &AccessContext::default(), |_| ()),
            Err(Error::Corrupted)
        ));
    }

    #[test]
    fn legacy_raw_entries_can_be_adopted_once() {
        let (_dir, mut vault, _) = unlocked();
        let (name, value) = (format!("messenger/{}", random()), random());
        vault.put(&name, Secret::new(value.clone())).unwrap();
        // `messenger/` stays reserved for typed names (RustyClaw service records),
        // so such an entry is adopted under a new name.
        let (adopted, renamed) = (random(), random());
        vault.put(&adopted, Secret::new(value.clone())).unwrap();
        let mut target = meta(CredentialKind::ApiKey, AccessPolicy::WithApproval);
        assert!(matches!(
            vault.adopt_raw(&name, &name, &target),
            Err(Error::InvalidName)
        ));
        // Internal and typed keys are not legacy entries.
        for internal in ["__rustyclaw_totp_secret", "cred:x", "val:x", "service:x"] {
            assert!(matches!(
                vault.adopt_raw(internal, &renamed, &target),
                Err(Error::InvalidName)
            ));
        }
        // A rename may not shadow another untyped entry.
        assert!(matches!(
            vault.adopt_raw(&name, &adopted, &target),
            Err(Error::InvalidName)
        ));
        target.kind = CredentialKind::UsernamePassword;
        assert!(matches!(
            vault.adopt_raw(&adopted, &adopted, &target),
            Err(Error::KindMismatch)
        ));
        target.kind = CredentialKind::Token;
        vault.adopt_raw(&adopted, &adopted, &target).unwrap();
        assert_eq!(vault.names().unwrap(), std::slice::from_ref(&name));
        vault.adopt_raw(&name, &renamed, &target).unwrap();
        assert!(vault.names().unwrap().is_empty());
        assert!(vault.credential(&renamed).is_ok());
        let mut step = StepUpWindow::default();
        step.grant(Instant::now(), vault.generation());
        let got = vault
            .reveal_credential(&adopted, &step, Instant::now(), |v| match v {
                CredentialValue::Single(s) => s.expose(str::to_owned),
                _ => panic!("wrong shape"),
            })
            .unwrap();
        assert_eq!(got, value);
        assert!(matches!(
            vault.adopt_raw(&adopted, &adopted, &target),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn rejects_mismatched_kinds_names_and_corrupted_metadata() {
        let (_dir, mut vault, _) = unlocked();
        let value = || CredentialValue::Single(Secret::new(random()));
        assert!(matches!(
            vault.put_credential(
                &random(),
                &meta(CredentialKind::SshKey, AccessPolicy::Always),
                value()
            ),
            Err(Error::KindMismatch)
        ));
        for bad in ["", "a:user", "__x", "messenger/bot"] {
            assert!(matches!(
                vault.put_credential(
                    bad,
                    &meta(CredentialKind::Token, AccessPolicy::Always),
                    value()
                ),
                Err(Error::InvalidName)
            ));
        }
        let name = random();
        vault
            .commit(|inner| inner.set(&format!("cred:{name}"), "{not json"))
            .unwrap();
        vault.set_agent_access(true).unwrap();
        assert!(matches!(vault.credential(&name), Err(Error::Corrupted)));
        assert!(matches!(
            vault.use_credential(&name, &AccessContext::default(), |_| ()),
            Err(Error::Corrupted)
        ));
    }

    #[test]
    fn destination_use_requires_exact_binding_and_enabled_token() {
        let (_dir, mut vault, _) = unlocked();
        let name = random();
        let value = random();
        let origin = format!("https://{}.test", random());
        let mut held = meta(CredentialKind::ApiKey, AccessPolicy::SkillOnly(vec![]));
        vault
            .put_credential(
                &name,
                &held,
                CredentialValue::Single(Secret::new(value.clone())),
            )
            .unwrap();
        let send = |vault: &Vault, origin: &str| {
            vault.use_for_destination(&name, origin, |s| s.expose(str::to_owned))
        };
        assert!(matches!(
            send(&vault, &origin),
            Err(Error::Denied(Denial::DestinationNotBound))
        ));
        assert!(matches!(
            vault.check_destination(&name, &origin),
            Err(Error::Denied(Denial::DestinationNotBound))
        ));
        held.destinations = vec![origin.clone()];
        vault
            .update_credential(&name, |m| *m = held.clone())
            .unwrap();
        // Agent access stays off: this path never hands the value to an agent.
        assert_eq!(send(&vault, &origin).unwrap(), value);
        vault.check_destination(&name, &origin).unwrap();
        for other in [
            format!("{origin}:8443"),
            origin.replace("https", "http"),
            format!("{origin}.evil"),
        ] {
            assert!(matches!(
                send(&vault, &other),
                Err(Error::Denied(Denial::DestinationNotBound))
            ));
        }
        vault
            .update_credential(&name, |m| m.disabled = true)
            .unwrap();
        assert!(matches!(
            send(&vault, &origin),
            Err(Error::Denied(Denial::Disabled))
        ));
        let login = random();
        let mut login_meta = meta(CredentialKind::UsernamePassword, AccessPolicy::Always);
        login_meta.destinations = vec![origin.clone()];
        vault
            .put_credential(
                &login,
                &login_meta,
                CredentialValue::UserPass {
                    username: Secret::new(random()),
                    password: Secret::new(random()),
                },
            )
            .unwrap();
        assert!(matches!(
            vault.use_for_destination(&login, &origin, |_| ()),
            Err(Error::Denied(Denial::UnsupportedKind))
        ));
    }

    #[test]
    fn an_ssh_key_signs_only_userauth_for_a_bound_destination() {
        let (_dir, mut vault, _) = unlocked();
        let name = random();
        let (private, public) = crate::generate_ssh_key("t").unwrap();
        let destination = format!("ssh://{}.test:22", random());
        let mut held = meta(CredentialKind::SshKey, AccessPolicy::SkillOnly(vec![]));
        vault
            .put_credential(
                &name,
                &held,
                CredentialValue::SshKeyPair {
                    private_key: Secret::new(private.to_string()),
                    public_key: Secret::new(public.clone()),
                },
            )
            .unwrap();
        let key = ssh_key::PublicKey::from_openssh(&public).unwrap();
        let data = crate::ssh::tests::userauth(&key, b"publickey", None);
        assert!(matches!(
            vault.ssh_for_destination(&name, &destination, Some(&data)),
            Err(Error::Denied(Denial::DestinationNotBound))
        ));
        held.destinations = vec![destination.clone()];
        vault
            .update_credential(&name, |m| *m = held.clone())
            .unwrap();
        // Agent access stays off: no agent receives the key.
        let listed = vault
            .ssh_for_destination(&name, &destination, None)
            .unwrap();
        assert_eq!(listed.public_key, key.to_bytes().unwrap());
        assert_eq!(listed.signature, None);
        let signed = vault
            .ssh_for_destination(&name, &destination, Some(&data))
            .unwrap();
        let signature = <ssh_key::Signature as ssh_encoding::Decode>::decode(
            &mut signed.signature.unwrap().as_slice(),
        )
        .unwrap();
        signature::Verifier::verify(&key, &data, &signature).unwrap();
        assert!(matches!(
            vault.ssh_for_destination(&name, &destination, Some(random().as_bytes())),
            Err(Error::SshKey(crate::SshKeyError::NotUserAuth(_)))
        ));
        for other in [
            destination.replace(":22", ":2222"),
            destination.replace(".test", ".evil"),
        ] {
            assert!(matches!(
                vault.ssh_for_destination(&name, &other, None),
                Err(Error::Denied(Denial::DestinationNotBound))
            ));
        }
        // A stored public key of another key is a damaged record.
        let (_, stranger) = crate::generate_ssh_key("s").unwrap();
        let mismatched = random();
        vault
            .put_credential(
                &mismatched,
                &held,
                CredentialValue::SshKeyPair {
                    private_key: Secret::new(private.to_string()),
                    public_key: Secret::new(stranger),
                },
            )
            .unwrap();
        assert!(matches!(
            vault.ssh_for_destination(&mismatched, &destination, None),
            Err(Error::SshKey(crate::SshKeyError::Mismatch))
        ));
        vault
            .update_credential(&name, |m| m.disabled = true)
            .unwrap();
        assert!(matches!(
            vault.ssh_for_destination(&name, &destination, None),
            Err(Error::Denied(Denial::Disabled))
        ));
        let token = random();
        let mut token_meta = meta(CredentialKind::ApiKey, AccessPolicy::Always);
        token_meta.destinations = vec![destination.clone()];
        vault
            .put_credential(
                &token,
                &token_meta,
                CredentialValue::Single(Secret::new(random())),
            )
            .unwrap();
        assert!(matches!(
            vault.ssh_for_destination(&token, &destination, None),
            Err(Error::Denied(Denial::UnsupportedKind))
        ));
    }

    #[test]
    fn reveal_needs_an_active_step_up_window() {
        let (_dir, mut vault, password) = unlocked();
        let name = random();
        let value = random();
        let mut held = meta(CredentialKind::Token, AccessPolicy::Always);
        held.disabled = true;
        vault
            .put_credential(
                &name,
                &held,
                CredentialValue::Single(Secret::new(value.clone())),
            )
            .unwrap();
        let start = Instant::now();
        let mut window = StepUpWindow::default();
        let reveal = |vault: &Vault, w: &StepUpWindow, at| {
            vault.reveal_credential(&name, w, at, |v| match v {
                CredentialValue::Single(s) => s.expose(str::to_owned),
                _ => panic!("wrong shape"),
            })
        };
        assert!(reveal(&vault, &window, start).is_err());
        window.grant(start, vault.generation());
        assert_eq!(reveal(&vault, &window, start).unwrap(), value);
        assert!(reveal(&vault, &window, start + StepUpWindow::DURATION).is_err());
        window.grant(start, vault.generation());
        window.revoke();
        assert!(reveal(&vault, &window, start).is_err());
        // A step-up granted before a lock does not survive the next unlock.
        window.grant(start, vault.generation());
        vault.lock();
        vault.unlock(&password).unwrap();
        assert!(matches!(
            reveal(&vault, &window, start),
            Err(Error::Denied(Denial::AuthenticationRequired))
        ));
    }
}
