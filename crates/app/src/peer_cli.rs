//! `agent206 peer`: the gateways paired with this one (FED-001).
//!
//! Pairing needs the fingerprint the user confirmed with the other gateway:
//! without `--fingerprint`, `pair` shows the key's fingerprint to check and
//! changes nothing.
use a206_core::{Command, Reply, peers::Peer};
use a206_runtime::client::Client;
use anyhow::{Result, bail};
use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum PeerAction {
    /// Pair with another gateway under NAME. Run once without
    /// `--fingerprint` to see the key's fingerprint, confirm it with the
    /// other gateway's owner, then run again with it.
    Pair {
        /// The name to know it by: 1 to 64 of a-z, 0-9, - and _.
        name: String,
        /// Its public key: an OpenSSH `ssh-ed25519 AAAA…` line.
        #[arg(long)]
        key: String,
        /// The fingerprint confirmed with the other gateway (`SHA256:…`).
        #[arg(long)]
        fingerprint: Option<String>,
    },
    /// Remove a pairing.
    Unpair {
        /// The paired gateway's name.
        name: String,
    },
}

pub async fn run(client: &Client, action: Option<PeerAction>) -> Result<()> {
    match action {
        None => {
            print!("{}", render(&peers(client.call(Command::Peers).await?)?));
            Ok(())
        }
        Some(PeerAction::Pair {
            name,
            key,
            fingerprint: None,
        }) => {
            let (_, fingerprint) = a206_core::peers::peer_key(&key)?;
            let _ = name;
            bail!(
                "nothing was paired. The key's fingerprint is {fingerprint}. Confirm it with \
                 the other gateway's owner, then run the same command again, with the same \
                 gateway and data-dir options, adding --fingerprint {fingerprint}"
            )
        }
        Some(PeerAction::Pair {
            name,
            key,
            fingerprint: Some(fingerprint),
        }) => {
            let reply = client
                .call(Command::PairPeer {
                    name,
                    key,
                    fingerprint,
                })
                .await?;
            match reply {
                Reply::Peer(peer) => {
                    println!("Paired with {} ({}).", peer.name, peer.fingerprint);
                    Ok(())
                }
                Reply::Error(report) => Err(report.into()),
                _ => bail!("unexpected gateway reply"),
            }
        }
        Some(PeerAction::Unpair { name }) => match client
            .call(Command::UnpairPeer { name: name.clone() })
            .await?
        {
            Reply::Ok => {
                println!("Unpaired {name}.");
                Ok(())
            }
            Reply::Error(report) => Err(report.into()),
            _ => bail!("unexpected gateway reply"),
        },
    }
}

fn peers(reply: Reply) -> Result<Vec<Peer>> {
    match reply {
        Reply::Peers(peers) => Ok(peers),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("unexpected gateway reply"),
    }
}

/// One line per paired gateway: name, fingerprint, key.
fn render(peers: &[Peer]) -> String {
    if peers.is_empty() {
        return "No gateway is paired with this one.\n".to_owned();
    }
    peers
        .iter()
        .map(|peer| format!("{}\t{}\t{}\n", peer.name, peer.fingerprint, peer.key))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_gateways_are_listed_one_per_line() {
        assert_eq!(render(&[]), "No gateway is paired with this one.\n");
        let peer = Peer {
            name: "lab".into(),
            key: "ssh-ed25519 AAAA".into(),
            fingerprint: "SHA256:abc".into(),
            paired_at: 1,
        };
        assert_eq!(render(&[peer]), "lab\tSHA256:abc\tssh-ed25519 AAAA\n");
    }
}
