//! End-to-end, broker-authenticated vault setup. The HTTP/SSH bridge carries
//! only Noise messages; passwords and enrollment seeds terminate in the UI and
//! broker. The broker public key must be obtained through a trusted channel.
#![forbid(unsafe_code)]
use a206_core::ErrorReport;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub mod panel;

const PATTERN: &str = "Noise_NK_25519_ChaChaPoly_SHA256";
const PROLOGUE: &[u8] = b"Agent206 vault setup v1";
pub const MAX_MESSAGE: usize = 65535;
pub const IMPORT_REVIEW_VERSION: u16 = 1;
/// First broker protocol that implements connection-owned reviewed imports.
pub const REVIEWED_IMPORT_BROKER_VERSION: u16 = 11;
pub const CREDENTIALS_BROKER_VERSION: u16 = 17;
/// First broker that accepts agent-access changes through the encrypted panel.
pub const AGENT_ACCESS_BROKER_VERSION: u16 = 18;
/// First broker that accepts credential-state changes through the encrypted panel.
pub const CREDENTIAL_STATE_BROKER_VERSION: u16 = 19;
/// First broker that accepts destination edits through the encrypted panel.
pub const CREDENTIAL_DESTINATIONS_BROKER_VERSION: u16 = 20;
/// First broker accepting policy changes through the encrypted panel.
pub const CREDENTIAL_POLICY_BROKER_VERSION: u16 = 21;
/// First broker accepting authenticator removal through an explicitly local
/// encrypted channel. Ordinary/network channels cannot remove enrollment.
pub const TOTP_REMOVAL_BROKER_VERSION: u16 = 23;
/// First broker accepting credential deletion through the encrypted panel.
pub const CREDENTIAL_DELETE_BROKER_VERSION: u16 = 24;
/// First broker that shows and replaces a credential's agent access list
/// through the encrypted panel (AUTH-096).
pub const AGENT_LISTS_BROKER_VERSION: u16 = 37;
/// Largest agent access list, encoded, that the panel reads or sends. Two of
/// them (the list read and its replacement) fit one channel message; a
/// longer list is changed with the trusted local CLI.
pub const MAX_PANEL_AGENT_LIST_BYTES: usize = 24 * 1024;
pub const MAX_POLICY_SCOPES: usize = 64;
pub const MAX_POLICY_SCOPE_BYTES: usize = 256;
pub const CREDENTIALS_SCHEMA_VERSION: u16 = 1;
pub const MAX_CREDENTIAL_PAGE: u16 = 50;
pub const MAX_CREDENTIAL_PAGE_BYTES: usize = 48 * 1024;
pub const MAX_API_KEY_BYTES: usize = 16 * 1024;
pub const MAX_CREDENTIAL_NAME_BYTES: usize = 256;
pub const MAX_CREDENTIAL_LABEL_BYTES: usize = 256;
pub const MAX_CREDENTIAL_DESTINATION_BYTES: usize = 2048;
pub use a206_vault_types::{
    AccessPolicy, AgentEntry, AgentLevel, AgentList, CredentialKind, CredentialMeta, EntryDisabler,
};

/// Whether `list` is small enough for the panel to carry
/// ([`MAX_PANEL_AGENT_LIST_BYTES`]).
pub fn panel_carries(list: &AgentList) -> bool {
    rmp_serde::to_vec_named(list).is_ok_and(|bytes| bytes.len() <= MAX_PANEL_AGENT_LIST_BYTES)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialPage {
    #[serde(default)]
    pub version: u16,
    pub entries: Vec<(String, CredentialMeta)>,
    /// Exclusive name cursor. Ordering is by name; a refresh starts over.
    pub next: Option<String>,
    pub total: usize,
    /// Untyped entries remain hidden and locked; this is only a count.
    pub legacy_count: usize,
    /// Who owns and who stored each entry, one per entry in the same order
    /// (AUTH-091, AUTH-100); empty from a broker that does not say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<CredentialOrigin>,
}

/// Where a credential came from: the agent that owns it (none: the user)
/// and the agent that stored it from a value it obtained elsewhere (none:
/// the user entered it or the vault generated it).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialOrigin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_by: Option<String>,
}

impl CredentialOrigin {
    /// Whether every agent it names is a well-formed agent ID.
    pub fn valid(&self) -> bool {
        [&self.owner, &self.stored_by]
            .into_iter()
            .flatten()
            .all(|agent| a206_vault_types::valid_agent_id(agent))
    }
}

/// Public identity of a source held privately by this broker connection.
/// This describes file bytes, not decrypted contents or format validity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReview {
    #[serde(default)]
    pub version: u16,
    pub id: a206_core::Id,
    pub source: std::path::PathBuf,
    pub bytes: u64,
    pub sha256: [u8; 32],
}
/// Confirmed copy, with receipt failure kept as an explicit partial result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportApplied {
    pub version: u16,
    pub review: ImportReview,
    pub receipt: Option<std::path::PathBuf>,
    pub receipt_error: Option<ErrorReport>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("vault channel authentication failed; reconnect and verify the broker key")]
    Noise(#[from] snow::Error),
    #[error("vault channel message exceeds its limit")]
    TooLarge,
    #[error("could not encode the vault channel message")]
    Encode(#[from] rmp_serde::encode::Error),
    #[error("could not decode the vault channel message")]
    Decode(#[from] rmp_serde::decode::Error),
}
fn builder() -> Result<snow::Builder<'static>, Error> {
    Ok(snow::Builder::new(PATTERN.parse()?).prologue(PROLOGUE)?)
}
/// Per-broker-lifetime key. Private material never leaves the broker.
pub struct Identity {
    private: Zeroizing<Vec<u8>>,
    pub public: Vec<u8>,
}
impl Identity {
    pub fn generate() -> Result<Self, Error> {
        let keys = builder()?.generate_keypair()?;
        Ok(Self {
            private: Zeroizing::new(keys.private),
            public: keys.public,
        })
    }
    pub fn accept(&self, first: &[u8]) -> Result<(Channel, Vec<u8>), Error> {
        bounded(first)?;
        let mut state = builder()?
            .local_private_key(&self.private)?
            .build_responder()?;
        let mut scratch = Zeroizing::new(vec![0; MAX_MESSAGE]);
        state.read_message(first, &mut scratch)?;
        let n = state.write_message(&[], &mut scratch)?;
        let reply = scratch[..n].to_vec();
        Ok((Channel(state.into_transport_mode()?), reply))
    }
}
pub struct Handshake(snow::HandshakeState);
impl Handshake {
    pub fn start(public: &[u8]) -> Result<(Self, Vec<u8>), Error> {
        let mut state = builder()?.remote_public_key(public)?.build_initiator()?;
        let mut first = vec![0; MAX_MESSAGE];
        let n = state.write_message(&[], &mut first)?;
        first.truncate(n);
        Ok((Self(state), first))
    }
    pub fn finish(mut self, response: &[u8]) -> Result<Channel, Error> {
        bounded(response)?;
        self.0
            .read_message(response, &mut Zeroizing::new(vec![0; MAX_MESSAGE]))?;
        Ok(Channel(self.0.into_transport_mode()?))
    }
}
/// Sequential transport nonces reject replay, reordering and cross-session
/// substitution. A lost HTTP response invalidates the session; mutations are
/// never automatically retried after an ambiguous result.
pub struct Channel(snow::TransportState);
impl Channel {
    pub fn seal<T: Serialize>(&mut self, value: &T) -> Result<Vec<u8>, Error> {
        let plain = Zeroizing::new(rmp_serde::to_vec_named(value)?);
        if plain.len() > MAX_MESSAGE - 16 {
            return Err(Error::TooLarge);
        }
        let mut out = vec![0; plain.len() + 16];
        let n = self.0.write_message(&plain, &mut out)?;
        out.truncate(n);
        Ok(out)
    }
    pub fn open<T: serde::de::DeserializeOwned>(&mut self, bytes: &[u8]) -> Result<T, Error> {
        bounded(bytes)?;
        let mut plain = Zeroizing::new(vec![0; bytes.len()]);
        let n = self.0.read_message(bytes, &mut plain)?;
        Ok(rmp_serde::from_slice(&plain[..n])?)
    }
}
fn bounded(bytes: &[u8]) -> Result<(), Error> {
    if bytes.len() > MAX_MESSAGE {
        Err(Error::TooLarge)
    } else {
        Ok(())
    }
}

/// The deliberately limited setup surface. No reveal, export, provider calls,
/// grants, shutdown, or arbitrary broker requests can travel through it.
#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    CredentialPage {
        version: u16,
        after: Option<String>,
        limit: u16,
    },
    /// User-only addition, always approval-required and never an overwrite.
    AddApiKey {
        version: u16,
        name: String,
        label: String,
        destinations: Vec<String>,
        value: Secret,
    },
    Status,
    ReviewVaultImport {
        version: u16,
        source: std::path::PathBuf,
    },
    ApplyVaultImport {
        version: u16,
        review: a206_core::Id,
        password: Secret,
        totp: Option<Secret>,
    },
    CancelVaultImport {
        version: u16,
    },
    Unlock {
        password: Secret,
        totp: Option<Secret>,
        create: bool,
    },
    Lock,
    StepUp {
        password: Option<Secret>,
        totp: Option<Secret>,
    },
    BeginTotp {
        account: String,
    },
    ConfirmTotp {
        code: Secret,
    },
    CancelTotp,
    RemoveTotp {
        password: Secret,
        code: Secret,
    },
    PairGateway,
    SetAgentAccess {
        enabled: bool,
    },
    SetCredentialDisabled {
        name: String,
        disabled: bool,
    },
    SetCredentialDestinations {
        name: String,
        destinations: Vec<String>,
    },
    SetCredentialPolicy {
        name: String,
        policy: AccessPolicy,
    },
    DeleteCredential {
        name: String,
    },
    /// A credential's agent access list (AUTH-096).
    AgentList {
        name: String,
    },
    /// Replace a credential's agent access list, after step-up, if it is
    /// still `expected` on the same credential (`incarnation`), as
    /// [`Reply::AgentList`] gave them (AUTH-083).
    SetAgentList {
        name: String,
        incarnation: Option<String>,
        expected: AgentList,
        agents: AgentList,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub exists: bool,
    pub unlocked: bool,
    pub totp_enrolled: Option<bool>,
    pub agent_access: Option<bool>,
    pub step_up_active: bool,
    pub gateway_paired: Option<bool>,
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    CredentialPage(CredentialPage),
    Ok,
    VaultImportReview(ImportReview),
    VaultImportApplied(ImportApplied),
    Status(Status),
    TotpEnrollment {
        otpauth_url: Secret,
        manual_key: Secret,
        expires_at: u64,
    },
    GatewayPairing {
        token: Secret,
    },
    Error(Failure),
    /// Which credential of that name the list belongs to (it changes when
    /// the credential is deleted and created again) and its agents. Last, so
    /// the variants before it keep their places on the wire.
    AgentList {
        incarnation: Option<String>,
        agents: AgentList,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Code {
    Other,
    ImportReviewUnavailable,
    ImportSourceChanged,
    TotpRequired,
    TotpReplayed,
    StepUpRequired,
    AuthenticationFailed,
    ClockDrift,
    TotpRemovalUnavailable,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{report}")]
pub struct Failure {
    pub code: Code,
    #[source]
    pub report: ErrorReport,
}
/// Secret-bearing data never implements a value-revealing Debug.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(Zeroizing<String>);
impl Secret {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}
/// Authenticated HTTP relay. IDs identify private broker connections, not keys.
#[derive(Debug, Serialize, Deserialize)]
pub enum RelayRequest {
    Key,
    Open {
        #[serde(with = "serde_bytes")]
        first: Vec<u8>,
    },
    Exchange {
        session: String,
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
    },
    Close {
        session: String,
    },
}
#[derive(Debug, Serialize, Deserialize)]
pub enum RelayReply {
    Key(Vec<u8>),
    Opened {
        /// Negotiated for this specific socket. Older web relays omit it;
        /// absence permits legacy setup but never reviewed migration.
        #[serde(default)]
        broker_version: u16,
        session: String,
        #[serde(with = "serde_bytes")]
        response: Vec<u8>,
    },
    Message(#[serde(with = "serde_bytes")] Vec<u8>),
    Closed,
    Error(ErrorReport),
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn older_relay_open_reply_does_not_claim_migration_support() {
        #[derive(Serialize)]
        enum Older {
            Opened { session: String, response: Vec<u8> },
        }
        let session = a206_core::Id::new_v4().to_string();
        let bytes = rmp_serde::to_vec_named(&Older::Opened {
            session: session.clone(),
            response: vec![1, 2, 3],
        })
        .unwrap();
        let RelayReply::Opened {
            broker_version,
            session: actual,
            response,
        } = rmp_serde::from_slice(&bytes).unwrap()
        else {
            panic!("missing open reply")
        };
        assert_eq!(broker_version, 0);
        assert_eq!(actual, session);
        assert_eq!(response, vec![1, 2, 3]);
    }
    fn pair() -> (Channel, Channel) {
        let identity = Identity::generate().unwrap();
        let (hello, first) = Handshake::start(&identity.public).unwrap();
        let (broker, response) = identity.accept(&first).unwrap();
        (hello.finish(&response).unwrap(), broker)
    }
    #[test]
    fn authenticated_encryption_roundtrip_and_replay_denial() {
        let (mut ui, mut broker) = pair();
        let secret = "sensitive password";
        let ciphertext = ui
            .seal(&Request::Unlock {
                password: Secret::new(secret.into()),
                totp: None,
                create: true,
            })
            .unwrap();
        assert!(
            !ciphertext
                .windows(secret.len())
                .any(|w| w == secret.as_bytes())
        );
        assert!(matches!(
            broker.open::<Request>(&ciphertext).unwrap(),
            Request::Unlock { create: true, .. }
        ));
        assert!(broker.open::<Request>(&ciphertext).is_err());
        let reply = broker.seal(&Reply::Ok).unwrap();
        assert!(matches!(ui.open::<Reply>(&reply).unwrap(), Reply::Ok));
    }
    #[test]
    fn substituted_key_tampering_reordering_and_other_sessions_fail() {
        let identity = Identity::generate().unwrap();
        let impostor = Identity::generate().unwrap();
        let (_, first) = Handshake::start(&identity.public).unwrap();
        assert!(impostor.accept(&first).is_err());
        let (mut ui, mut broker) = pair();
        let first = ui.seal(&Request::Status).unwrap();
        let mut second = ui.seal(&Request::Lock).unwrap();
        assert!(broker.open::<Request>(&second).is_err());
        second[0] ^= 1;
        assert!(broker.open::<Request>(&second).is_err());
        let (_, mut other) = pair();
        assert!(other.open::<Request>(&first).is_err());
        assert!(matches!(
            broker.open::<Request>(&first).unwrap(),
            Request::Status
        ));
        assert!(ui.seal(&vec![0u8; MAX_MESSAGE]).is_err());
    }
}
