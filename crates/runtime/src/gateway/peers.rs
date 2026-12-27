//! Pairing with other gateways (FED-001, FED-003). Only the user pairs: these
//! are user commands, and no tool reaches them.
use super::{Gateway, GatewayError, Result};
use a206_core::EventKind;
use a206_core::peers::{Peer, PeerKeyError, peer_key};

impl Gateway {
    pub(super) fn list_peers(&self) -> Result<Vec<Peer>> {
        Ok(self.lock()?.peers()?)
    }

    /// Record the gateway that proves itself with `key` as `name`, once the
    /// `fingerprint` the user confirmed is that key's.
    pub(super) fn pair_peer(&self, name: &str, key: &str, fingerprint: &str) -> Result<Peer> {
        if !a206_core::valid_gateway_name(name) {
            return Err(GatewayError::Invalid(
                "a paired gateway's name is 1 to 64 of a-z, 0-9, - and _",
            ));
        }
        let (key, actual) = peer_key(key).map_err(|error| {
            GatewayError::Invalid(match error {
                PeerKeyError::NotEd25519 => "a paired gateway's key must be an ssh-ed25519 line",
                PeerKeyError::Base64 => "the key's base64 is malformed",
                PeerKeyError::Malformed => "the key's bytes are not an Ed25519 public key",
            })
        })?;
        if fingerprint.trim() != actual {
            return Err(GatewayError::Invalid(
                "the key's fingerprint is not the one confirmed; check it with the other gateway",
            ));
        }
        let peer = Peer {
            name: name.to_owned(),
            key,
            fingerprint: actual,
            paired_at: crate::provider::now(),
        };
        // Checked and written under one lock, so two pairings cannot both
        // take a name or a key.
        let mut store = self.lock()?;
        if let Some(existing) = store.peer_named_or_holding(&peer.name, &peer.key)? {
            return Err(GatewayError::Conflict(if existing.name == peer.name {
                "a gateway is already paired under that name; unpair it first"
            } else {
                "that key is already paired under another name"
            }));
        }
        store.add_peer(&peer)?;
        store.persist(Some(EventKind::SettingsChanged))?;
        Ok(peer)
    }

    pub(super) fn unpair_peer(&self, name: &str) -> Result<()> {
        let mut store = self.lock()?;
        if !store.remove_peer(name)? {
            return Err(GatewayError::NotFound(
                "no gateway is paired under that name",
            ));
        }
        store.persist(Some(EventKind::SettingsChanged))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Command, ErrorKind, Id, Reply};
    use a206_protocol::Request;
    use base64::Engine as _;

    fn line(key: [u8; 32]) -> String {
        let mut blob = Vec::new();
        blob.extend_from_slice(&11u32.to_be_bytes());
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&32u32.to_be_bytes());
        blob.extend_from_slice(&key);
        format!(
            "ssh-ed25519 {} other gateway",
            base64::engine::general_purpose::STANDARD.encode(blob)
        )
    }

    async fn send(gateway: &Gateway, body: Command) -> Reply {
        gateway
            .request(Request {
                id: Id::new_v4(),
                body,
            })
            .await
            .body
    }

    /// How often clients were told that the settings changed.
    fn settings_changed(gateway: &Gateway) -> usize {
        let changed = |kind: &EventKind| *kind == EventKind::SettingsChanged;
        gateway.app_desk().activity(9, changed).unwrap().len()
    }

    fn refused(reply: Reply) -> ErrorKind {
        match reply {
            Reply::Error(report) => report.kind,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_gateway_is_paired_only_with_the_fingerprint_the_user_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = Gateway::open(dir.path()).unwrap();
        let key = line([3; 32]);
        let (_, fingerprint) = peer_key(&key).unwrap();
        let other = peer_key(&line([4; 32])).unwrap().1;
        let pair = |name: &str, key: &str, fingerprint: &str| Command::PairPeer {
            name: name.into(),
            key: key.into(),
            fingerprint: fingerprint.into(),
        };
        // A fingerprint the key does not have is refused.
        assert_eq!(
            refused(send(&gateway, pair("lab", &key, &other)).await),
            ErrorKind::InvalidRequest
        );
        assert_eq!(send(&gateway, Command::Peers).await, Reply::Peers(vec![]));
        // So is a name no profile could give it, or a key of another type.
        assert_eq!(
            refused(send(&gateway, pair("Lab Gateway", &key, &fingerprint)).await),
            ErrorKind::InvalidRequest
        );
        assert_eq!(
            refused(
                send(
                    &gateway,
                    pair("lab", &key.replace("ssh-ed25519", "ssh-rsa"), &fingerprint)
                )
                .await
            ),
            ErrorKind::InvalidRequest
        );
        let Reply::Peer(peer) = send(&gateway, pair("lab", &key, &fingerprint)).await else {
            panic!("pairing with the confirmed fingerprint should succeed");
        };
        assert_eq!(peer.fingerprint, fingerprint);
        assert!(
            !peer.key.contains("other gateway"),
            "the comment is not kept"
        );
        // One gateway per name, and one name per key.
        assert_eq!(
            refused(
                send(
                    &gateway,
                    pair("lab", &line([5; 32]), &peer_key(&line([5; 32])).unwrap().1)
                )
                .await
            ),
            ErrorKind::Conflict
        );
        assert_eq!(
            refused(send(&gateway, pair("lab-2", &key, &fingerprint)).await),
            ErrorKind::Conflict
        );
        assert_eq!(
            send(&gateway, Command::Peers).await,
            Reply::Peers(vec![(*peer).clone()])
        );
        // Every client learns of it, and of nothing that was refused.
        assert_eq!(settings_changed(&gateway), 1);
        // Kept across a restart.
        drop(gateway);
        let gateway = Gateway::open(dir.path()).unwrap();
        assert_eq!(
            send(&gateway, Command::Peers).await,
            Reply::Peers(vec![(*peer).clone()])
        );
        // Unpairing removes it; unpairing again finds nothing.
        assert_eq!(
            send(&gateway, Command::UnpairPeer { name: "lab".into() }).await,
            Reply::Ok
        );
        assert_eq!(send(&gateway, Command::Peers).await, Reply::Peers(vec![]));
        assert_eq!(settings_changed(&gateway), 2);
        assert_eq!(
            refused(send(&gateway, Command::UnpairPeer { name: "lab".into() }).await),
            ErrorKind::NotFound
        );
    }
}
