//! What only a program on the user's own computer asks of their vault: a
//! credential's value, who owns it, and what agents lent each other. A page
//! in a browser is offered none of it.
use a206_broker::{WireSecret, WireValue};
pub use a206_vault::{Lease, LeaseEnd, LeaseState, LeaseTerms};
use a206_vault_channel::Secret;
use uuid::Uuid;

/// Approving a lease, giving a credential away and revealing one take a
/// step-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// What agents lent each other, open or ended lately (AUTH-089).
    Leases,
    /// Approve or refuse a lease that waits for the user (AUTH-086).
    Decide { lease: Uuid, approve: bool },
    /// End a lease now (AUTH-088).
    Revoke(Uuid),
    /// Make an agent the owner of a credential, or the user (AUTH-091).
    Give {
        credential: String,
        owner: Option<String>,
    },
    /// Show the value of a credential.
    Reveal(String),
}

#[derive(Debug)]
pub enum Answer {
    Leases(Vec<Lease>),
    Value(Vec<Part>),
    Done,
}

/// One part of a credential's value.
#[derive(Debug)]
pub struct Part {
    /// What the part is.
    pub label: String,
    pub secret: Secret,
}

/// The parts `value` is made of, in the order to show them.
pub(super) fn parts(value: &WireValue) -> Vec<Part> {
    let part = |label: &str, secret: &WireSecret| Part {
        label: label.to_owned(),
        secret: Secret::new(secret.expose().to_owned()),
    };
    match value {
        WireValue::Single(value) => vec![part("Value", value)],
        WireValue::UserPass { username, password } => {
            vec![part("Username", username), part("Password", password)]
        }
        WireValue::SshKeyPair {
            private_key,
            public_key,
        } => vec![
            part("Public key", public_key),
            part("Private key", private_key),
        ],
        WireValue::FormFields(fields) => fields.iter().map(|(name, v)| part(name, v)).collect(),
        WireValue::PaymentCard {
            cardholder,
            number,
            expiry,
            cvv,
            extra,
        } => {
            let mut parts = vec![
                part("Cardholder", cardholder),
                part("Number", number),
                part("Expires", expiry),
                part("Security code", cvv),
            ];
            parts.extend(extra.iter().map(|(name, v)| part(name, v)));
            parts
        }
    }
}
