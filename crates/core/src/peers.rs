//! Gateways paired with this one (FED-001): each recorded by a name the user
//! gives it and the Ed25519 public key it proves itself with, once the user
//! has confirmed that key's fingerprint with the other side.
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The only key type a peer may prove itself with.
pub const PEER_KEY_TYPE: &str = "ssh-ed25519";

/// A gateway paired with this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    /// The user's name for it, unique on this gateway ([a-z0-9-_]{1,64}).
    pub name: String,
    /// Its public key, as an OpenSSH line without the comment:
    /// `ssh-ed25519 AAAA…`.
    pub key: String,
    /// The key's fingerprint, `SHA256:` and unpadded base64, as OpenSSH
    /// shows it, which the user confirmed with the other side.
    pub fingerprint: String,
    /// When it was paired, in seconds since the Unix epoch.
    pub paired_at: u64,
}

/// Why a peer's key was not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PeerKeyError {
    #[error("a peer's key must be an OpenSSH line starting with {PEER_KEY_TYPE}")]
    NotEd25519,
    #[error("the key's base64 is malformed")]
    Base64,
    #[error("the key's bytes are not an Ed25519 public key")]
    Malformed,
}

/// `line`'s key in the form a peer is recorded with (type and base64, the
/// comment dropped), and its fingerprint.
pub fn peer_key(line: &str) -> Result<(String, String), PeerKeyError> {
    use base64::Engine as _;
    let mut parts = line.split_ascii_whitespace();
    if parts.next() != Some(PEER_KEY_TYPE) {
        return Err(PeerKeyError::NotEd25519);
    }
    let encoded = parts.next().ok_or(PeerKeyError::Base64)?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| PeerKeyError::Base64)?;
    // The wire form: string "ssh-ed25519", then string of 32 key bytes.
    let mut expected = Vec::with_capacity(4 + PEER_KEY_TYPE.len() + 4 + 32);
    expected.extend_from_slice(&(PEER_KEY_TYPE.len() as u32).to_be_bytes());
    expected.extend_from_slice(PEER_KEY_TYPE.as_bytes());
    expected.extend_from_slice(&32u32.to_be_bytes());
    if blob.len() != expected.len() + 32 || !blob.starts_with(&expected) {
        return Err(PeerKeyError::Malformed);
    }
    let fingerprint = format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&blob))
    );
    Ok((format!("{PEER_KEY_TYPE} {encoded}"), fingerprint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    fn line(key: [u8; 32]) -> String {
        let mut blob = Vec::new();
        blob.extend_from_slice(&11u32.to_be_bytes());
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&32u32.to_be_bytes());
        blob.extend_from_slice(&key);
        format!(
            "ssh-ed25519 {} lab gateway",
            base64::engine::general_purpose::STANDARD.encode(blob)
        )
    }

    #[test]
    fn a_peer_key_keeps_its_type_and_base64_and_gets_an_openssh_fingerprint() {
        let key: [u8; 32] = std::array::from_fn(|n| n as u8);
        let (kept, fingerprint) = peer_key(&line(key)).unwrap();
        assert!(kept.starts_with("ssh-ed25519 AAAA"), "{kept}");
        assert!(!kept.contains("lab gateway"), "the comment is dropped");
        assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
        assert!(!fingerprint.ends_with('='), "unpadded, as OpenSSH shows it");
        // Another key, another fingerprint.
        let other = peer_key(&line([7; 32])).unwrap().1;
        assert_ne!(fingerprint, other);
        // The same key with another comment is the same peer.
        assert_eq!(
            peer_key(&line(key).replace("lab gateway", "")).unwrap(),
            (kept, fingerprint)
        );
    }

    #[test]
    fn only_a_well_formed_ed25519_key_is_accepted() {
        let good = line([1; 32]);
        assert_eq!(
            peer_key(&good.replace("ssh-ed25519", "ssh-rsa")),
            Err(PeerKeyError::NotEd25519)
        );
        assert_eq!(peer_key("ssh-ed25519 !!!"), Err(PeerKeyError::Base64));
        assert_eq!(peer_key("ssh-ed25519"), Err(PeerKeyError::Base64));
        let short = base64::engine::general_purpose::STANDARD.encode(b"short");
        assert_eq!(
            peer_key(&format!("ssh-ed25519 {short}")),
            Err(PeerKeyError::Malformed)
        );
    }
}
