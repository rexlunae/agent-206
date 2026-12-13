//! Changes an agent asks for to credentials it, or an agent it manages,
//! owns (AUTH-092 – AUTH-094): the vault generates them, rotates the ones it
//! generated, sets their destinations and deletes them. It never stores a
//! value an agent supplies here, never changes a policy or an access list,
//! and never returns a secret: only an SSH key's public half.
use crate::{
    AgentEntry, AgentLevel, CredentialKind, CredentialMeta, CredentialValue, Error, Generated,
    MAX_OWNED_LABEL, OwnedChange, Secret, Vault,
    credential::{agents_key, incarnation_key, meta_key, owner_key, value_entries},
    reserved_credential_name,
};
use ssh_key::rand_core::{OsRng, RngCore};
use zeroize::Zeroizing;

/// Where the shape of a credential the vault generated is kept, so rotating
/// it makes another of that shape. Absent for a value the user put.
pub(crate) fn made_key(name: &str) -> String {
    format!("__a206_made:{name}")
}

/// Which agent stored a credential's value, obtained elsewhere (AUTH-100).
pub(crate) fn stored_key(name: &str) -> String {
    format!("__a206_stored:{name}")
}

/// A random value of `length` characters from `alphabet`, each drawn
/// uniformly from the OS CSPRNG by rejection sampling.
fn random_value(length: u16, alphabet: crate::Alphabet) -> Zeroizing<String> {
    let chars = alphabet.characters();
    // The largest multiple of the alphabet's size that fits in a byte:
    // bytes at or above it are drawn again, so no character is favoured.
    let limit = 256 - 256 % chars.len();
    let mut value = Zeroizing::new(String::with_capacity(usize::from(length)));
    let mut bytes = Zeroizing::new([0u8; 64]);
    while value.len() < usize::from(length) {
        OsRng.fill_bytes(&mut *bytes);
        for byte in bytes.iter().map(|b| usize::from(*b)) {
            if byte < limit && value.len() < usize::from(length) {
                value.push(char::from(chars[byte % chars.len()]));
            }
        }
    }
    value
}

/// `value` as the JSON the vault keeps.
fn json(value: &impl serde::Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|_| Error::Corrupted)
}

/// A new value of shape `made`, with the public key when it is an SSH key.
fn generate(made: Generated, name: &str) -> Result<(CredentialValue, Option<String>), Error> {
    Ok(match made {
        Generated::Random { length, alphabet } => (
            CredentialValue::Single(Secret::new(random_value(length, alphabet).to_string())),
            None,
        ),
        Generated::SshKey => {
            let (private, public) = crate::generate_ssh_key(name)?;
            (
                CredentialValue::SshKeyPair {
                    private_key: Secret::new(private.to_string()),
                    public_key: Secret::new(public.clone()),
                },
                Some(public),
            )
        }
    })
}

impl Vault {
    /// The shape the vault generated credential `name` in, if it did.
    fn made(&self, name: &str) -> Result<Option<Generated>, Error> {
        self.raw(&made_key(name))?
            .map(|json| {
                json.expose(|j| serde_json::from_str(j))
                    .map_err(|_| Error::Corrupted)
            })
            .transpose()
    }

    /// Apply `change`, asked for on behalf of `owner`, the agent that owns
    /// or is to own the credential (AUTH-092, AUTH-093). Only the broker
    /// calls this, for the gateway, which has checked that the asking agent
    /// is `owner` or manages it; `destinations` arrive as exact origins.
    /// Returns an SSH key's public key when one was generated.
    pub fn change_owned(
        &mut self,
        owner: &str,
        change: &OwnedChange,
    ) -> Result<Option<String>, Error> {
        if !crate::valid_agent_id(owner) {
            return Err(Error::InvalidName);
        }
        let name = change.name();
        if let OwnedChange::Generate {
            label,
            secret,
            destinations,
            ..
        } = change
        {
            return self.generate_owned(owner, name, label, *secret, destinations);
        }
        if self.credential_owner(name)?.as_deref() != Some(owner) {
            return Err(Error::NotOwned);
        }
        match change {
            OwnedChange::Generate { .. } => unreachable!("handled above"),
            OwnedChange::Rotate { .. } => {
                let made = self.made(name)?.ok_or(Error::NotGenerated)?;
                let (value, public) = generate(made, name)?;
                let entries = value_entries(name, &value);
                let stale = self.value_keys(name)?;
                self.commit(|inner| {
                    for key in stale {
                        crate::forget(inner, &key);
                    }
                    for (key, value) in &entries {
                        inner.set(key, value.as_str());
                    }
                })?;
                Ok(public)
            }
            OwnedChange::Destinations { destinations, .. } => {
                let destinations = destinations.clone();
                self.update_credential(name, |meta| meta.destinations = destinations)?;
                Ok(None)
            }
            OwnedChange::Delete { .. } => {
                self.delete_credential(name)?;
                Ok(None)
            }
        }
    }

    /// Create credential `name` for `owner`, generated as `made`, in one
    /// write: its record, value, owner, the owner's enabled `lend` entry
    /// (AUTH-093) and the shape it was made in.
    fn generate_owned(
        &mut self,
        owner: &str,
        name: &str,
        label: &str,
        made: Generated,
        destinations: &[String],
    ) -> Result<Option<String>, Error> {
        if !made.valid() {
            return Err(Error::InvalidName);
        }
        self.check_new_owned(owner, name, label)?;
        let kind = match made {
            Generated::Random { .. } => CredentialKind::Token,
            Generated::SshKey => CredentialKind::SshKey,
        };
        let (value, public) = generate(made, name)?;
        self.create_owned(
            owner,
            name,
            label,
            kind,
            &value,
            destinations,
            (made_key(name), json(&made)?),
        )?;
        Ok(public)
    }

    /// Store `value`, which agent `actor` obtained elsewhere, as a token
    /// owned by `owner` (AUTH-092, AUTH-099). It starts with no
    /// destinations, so it cannot be used until they are set (AUTH-100),
    /// and records which agent stored it. Only the broker calls this, for
    /// the gateway, which took the value from a tool result the model never
    /// saw it in.
    pub fn store_owned(
        &mut self,
        owner: &str,
        actor: &str,
        name: &str,
        label: &str,
        value: Secret,
    ) -> Result<(), Error> {
        if !crate::valid_agent_id(owner) || !crate::valid_agent_id(actor) {
            return Err(Error::InvalidName);
        }
        if value.expose(|v| v.is_empty() || v.len() > crate::MAX_STORED_VALUE) {
            return Err(Error::KindMismatch);
        }
        self.check_new_owned(owner, name, label)?;
        self.create_owned(
            owner,
            name,
            label,
            CredentialKind::Token,
            &CredentialValue::Single(value),
            &[],
            (stored_key(name), actor.to_owned()),
        )
    }

    /// The agent that stored credential `name`, when an agent stored a value
    /// it obtained elsewhere (AUTH-100).
    pub fn stored_by(&self, name: &str) -> Result<Option<String>, Error> {
        self.credential(name)?;
        Ok(self
            .raw(&stored_key(name))?
            .map(|id| id.expose(str::to_owned)))
    }

    /// Refuse a new credential `name` for `owner` that could not be
    /// created: a reserved or taken name, a control character in the name
    /// or label (a line break would reach a generated SSH key's comment and
    /// add an `authorized_keys` line), an empty or long label, or an owner
    /// already at its limit (AUTH-094).
    fn check_new_owned(&self, owner: &str, name: &str, label: &str) -> Result<(), Error> {
        if reserved_credential_name(name)
            || name.chars().any(char::is_control)
            || label.chars().any(char::is_control)
            || label.trim().is_empty()
            || label.chars().count() > MAX_OWNED_LABEL
        {
            return Err(Error::InvalidName);
        }
        if self.has_raw(&meta_key(name))? {
            return Err(Error::NameTaken);
        }
        if self.owned_by(owner)?.len() >= crate::MAX_OWNED_CREDENTIALS {
            return Err(Error::TooManyOwned);
        }
        Ok(())
    }

    /// Write a new credential for `owner` in one write: its record, value,
    /// owner, the owner's enabled `lend` entry (AUTH-093) and `origin`,
    /// the entry saying how it was made.
    #[allow(clippy::too_many_arguments)]
    fn create_owned(
        &mut self,
        owner: &str,
        name: &str,
        label: &str,
        kind: CredentialKind,
        value: &CredentialValue,
        destinations: &[String],
        origin: (String, String),
    ) -> Result<(), Error> {
        let meta = CredentialMeta {
            label: label.to_owned(),
            kind,
            // The default: each use waits for the user's approval until the
            // user chooses otherwise (AUTH-093: the agent never sets it).
            policy: Default::default(),
            description: None,
            disabled: false,
            destinations: destinations.to_vec(),
        };
        let mut list = crate::AgentList::new();
        list.insert(
            owner.to_owned(),
            AgentEntry {
                level: AgentLevel::Lend,
                disabled: None,
            },
        );
        let mut entries: Vec<(String, Zeroizing<String>)> = vec![
            (meta_key(name), Zeroizing::new(json(&meta)?)),
            (
                incarnation_key(name),
                Zeroizing::new(uuid::Uuid::new_v4().to_string()),
            ),
            (owner_key(name), Zeroizing::new(owner.to_owned())),
            (agents_key(name), Zeroizing::new(json(&list)?)),
            (origin.0, Zeroizing::new(origin.1)),
        ];
        entries.extend(value_entries(name, value));
        self.commit(|inner| {
            for (key, value) in &entries {
                inner.set(key, value.as_str());
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Alphabet, tests::unlocked};

    fn random() -> String {
        uuid::Uuid::new_v4().simple().to_string()
    }
    fn generate_change(name: &str, secret: Generated) -> OwnedChange {
        OwnedChange::Generate {
            name: name.to_owned(),
            label: random(),
            secret,
            destinations: vec!["https://api.example.invalid".into()],
        }
    }
    fn single(vault: &Vault, name: &str) -> String {
        match vault.load_value(name, CredentialKind::Token).unwrap() {
            CredentialValue::Single(value) => value.expose(str::to_owned),
            _ => panic!("not a single value"),
        }
    }

    #[test]
    fn random_values_have_the_length_and_alphabet_asked_for() {
        for alphabet in [
            Alphabet::Alphanumeric,
            Alphabet::Hex,
            Alphabet::Base64Url,
            Alphabet::Printable,
        ] {
            let value = random_value(crate::MAX_GENERATED_LENGTH, alphabet);
            assert_eq!(value.len(), usize::from(crate::MAX_GENERATED_LENGTH));
            assert!(value.bytes().all(|b| alphabet.characters().contains(&b)));
            assert_ne!(*value, *random_value(crate::MAX_GENERATED_LENGTH, alphabet));
        }
    }

    #[test]
    fn an_agent_owns_what_the_vault_generates_for_it_and_rotates_it() {
        let (_dir, mut vault, password) = unlocked();
        let (owner, name) = ("keeper", random());
        let made = Generated::Random {
            length: 40,
            alphabet: Alphabet::Hex,
        };
        assert_eq!(
            vault
                .change_owned(owner, &generate_change(&name, made))
                .unwrap(),
            None
        );
        vault.lock();
        vault.unlock(&password).unwrap();
        let meta = vault.credential(&name).unwrap();
        assert_eq!(meta.kind, CredentialKind::Token);
        assert_eq!(meta.policy, crate::AccessPolicy::WithApproval);
        assert_eq!(meta.destinations, ["https://api.example.invalid"]);
        assert_eq!(
            vault.credential_owner(&name).unwrap().as_deref(),
            Some(owner)
        );
        assert_eq!(
            crate::agent_may_use(&vault.agent_list(&name).unwrap(), owner),
            Ok(AgentLevel::Lend)
        );
        assert!(vault.credential_incarnation(&name).unwrap().is_some());
        let first = single(&vault, &name);
        assert_eq!(first.len(), 40);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));

        // Taken names are refused; so is a second agent's change.
        assert!(matches!(
            vault.change_owned(owner, &generate_change(&name, made)),
            Err(Error::NameTaken)
        ));
        let rotate = OwnedChange::Rotate { name: name.clone() };
        assert!(matches!(
            vault.change_owned("other", &rotate),
            Err(Error::NotOwned)
        ));
        assert_eq!(single(&vault, &name), first);

        vault.change_owned(owner, &rotate).unwrap();
        let second = single(&vault, &name);
        assert_ne!(second, first);
        assert_eq!(second.len(), 40);
        assert_eq!(
            vault.credential(&name).unwrap(),
            meta,
            "rotating keeps everything else"
        );

        let destinations = OwnedChange::Destinations {
            name: name.clone(),
            destinations: vec!["https://other.example.invalid".into()],
        };
        vault.change_owned(owner, &destinations).unwrap();
        assert_eq!(
            vault.credential(&name).unwrap().destinations,
            ["https://other.example.invalid"]
        );

        // Once the user puts a value of their own, it was not generated.
        vault
            .put_credential(&name, &meta, CredentialValue::Single(Secret::new(random())))
            .unwrap();
        assert!(matches!(
            vault.change_owned(owner, &rotate),
            Err(Error::NotGenerated)
        ));

        let delete = OwnedChange::Delete { name: name.clone() };
        assert!(matches!(
            vault.change_owned("other", &delete),
            Err(Error::NotOwned)
        ));
        vault.change_owned(owner, &delete).unwrap();
        assert!(matches!(vault.credential(&name), Err(Error::NotFound)));
        assert!(vault.raw(&made_key(&name)).unwrap().is_none());
        assert!(vault.owned_by(owner).unwrap().is_empty());
    }

    #[test]
    fn an_ssh_key_gives_the_agent_only_its_public_half() {
        let (_dir, mut vault, _) = unlocked();
        let (owner, name) = ("keeper", random());
        let public = vault
            .change_owned(owner, &generate_change(&name, Generated::SshKey))
            .unwrap()
            .unwrap();
        assert!(public.starts_with("ssh-ed25519 "));
        let stored = |vault: &Vault| match vault.load_value(&name, CredentialKind::SshKey).unwrap()
        {
            CredentialValue::SshKeyPair {
                private_key,
                public_key,
            } => (
                private_key.expose(str::to_owned),
                public_key.expose(str::to_owned),
            ),
            _ => panic!("not a key pair"),
        };
        let (private, stored_public) = stored(&vault);
        assert_eq!(stored_public, public);
        assert!(!public.contains(&private));
        let rotated = vault
            .change_owned(owner, &OwnedChange::Rotate { name: name.clone() })
            .unwrap()
            .unwrap();
        assert_ne!(rotated, public);
        assert_eq!(stored(&vault).1, rotated);
    }

    #[test]
    fn what_cannot_be_generated_is_refused_before_anything_is_written() {
        let (_dir, mut vault, _) = unlocked();
        let owner = "keeper";
        let short = Generated::Random {
            length: crate::MIN_GENERATED_LENGTH - 1,
            alphabet: Alphabet::Hex,
        };
        for change in [
            generate_change(&random(), short),
            generate_change("__a206_owner:x", Generated::SshKey),
            generate_change("has:colon", Generated::SshKey),
            generate_change("key\nssh-ed25519 AAAA extra", Generated::SshKey),
            OwnedChange::Generate {
                name: random(),
                label: " ".into(),
                secret: Generated::SshKey,
                destinations: vec![],
            },
        ] {
            assert!(
                matches!(vault.change_owned(owner, &change), Err(Error::InvalidName)),
                "{change:?}"
            );
        }
        assert!(matches!(
            vault.change_owned("Not An Id", &generate_change(&random(), Generated::SshKey)),
            Err(Error::InvalidName)
        ));
        assert!(vault.credentials().unwrap().is_empty());
        let made = Generated::Random {
            length: crate::MIN_GENERATED_LENGTH,
            alphabet: Alphabet::Alphanumeric,
        };
        for _ in 0..crate::MAX_OWNED_CREDENTIALS {
            vault
                .change_owned(owner, &generate_change(&random(), made))
                .unwrap();
        }
        assert!(matches!(
            vault.change_owned(owner, &generate_change(&random(), made)),
            Err(Error::TooManyOwned)
        ));
        // Another agent still may.
        vault
            .change_owned("other", &generate_change(&random(), made))
            .unwrap();
    }

    #[test]
    fn a_stored_value_starts_unbound_and_records_who_stored_it() {
        let (_dir, mut vault, password) = unlocked();
        let (name, value) = (random(), random());
        let store = |vault: &mut Vault, name: &str, value: &str| {
            vault.store_owned(
                "keeper",
                "boss",
                name,
                "signup key",
                Secret::new(value.to_owned()),
            )
        };
        store(&mut vault, &name, &value).unwrap();
        vault.lock();
        vault.unlock(&password).unwrap();
        let meta = vault.credential(&name).unwrap();
        assert_eq!(meta.kind, CredentialKind::Token);
        assert!(meta.destinations.is_empty());
        assert_eq!(meta.policy, crate::AccessPolicy::WithApproval);
        assert_eq!(single(&vault, &name), value);
        assert_eq!(vault.stored_by(&name).unwrap().as_deref(), Some("boss"));
        assert_eq!(
            vault.credential_owner(&name).unwrap().as_deref(),
            Some("keeper")
        );
        // A stored value was not generated, so it cannot be rotated.
        assert!(matches!(
            vault.change_owned("keeper", &OwnedChange::Rotate { name: name.clone() }),
            Err(Error::NotGenerated)
        ));
        assert!(matches!(
            store(&mut vault, &name, &value),
            Err(Error::NameTaken)
        ));
        assert!(matches!(
            store(&mut vault, &random(), ""),
            Err(Error::KindMismatch)
        ));
        assert!(matches!(
            store(
                &mut vault,
                &random(),
                &"x".repeat(crate::MAX_STORED_VALUE + 1)
            ),
            Err(Error::KindMismatch)
        ));
        // A label's limit counts characters, as the tool's schema does.
        let mut label = |label: String| {
            vault.store_owned("keeper", "boss", &random(), &label, Secret::new(random()))
        };
        label("键".repeat(crate::MAX_OWNED_LABEL)).unwrap();
        assert!(matches!(
            label("键".repeat(crate::MAX_OWNED_LABEL + 1)),
            Err(Error::InvalidName)
        ));
        // Once the user puts their own value, no agent stored it.
        vault
            .put_credential(&name, &meta, CredentialValue::Single(Secret::new(random())))
            .unwrap();
        assert_eq!(vault.stored_by(&name).unwrap(), None);
        vault
            .change_owned("keeper", &OwnedChange::Delete { name: name.clone() })
            .unwrap();
        assert!(vault.raw(&stored_key(&name)).unwrap().is_none());
    }
}
