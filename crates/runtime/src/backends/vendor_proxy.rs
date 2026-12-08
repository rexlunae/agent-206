//! The only way out of an ACP agent's sandbox: an HTTPS `CONNECT` proxy
//! that opens tunnels to the agent's own vendor hosts and nothing else.
//!
//! An agent under its own sign-in talks to its vendor directly, end to end
//! encrypted; this proxy sees only the host it asked for. Its commands share
//! the same limit, so a conversation without the network grant still has no
//! general network. Refused hosts are reported as backend activity, so the
//! user can see what an agent tried to reach and add a host it needs.
use a206_core::Ignore;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// The longest `CONNECT` request head the proxy reads.
const HEAD_LIMIT: usize = 8 * 1024;
/// How long a client may take to send its request head, and the proxy to
/// connect upstream.
const SETUP_TIMEOUT: Duration = Duration::from_secs(15);
/// The most tunnels one run may hold open at once.
const TUNNEL_LIMIT: usize = 32;

/// Whether `host` is one of `allowed`: an exact name, or under an entry
/// written with a leading dot (`.example.com` allows `api.example.com`).
pub fn allowed(host: &str, allowed: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    allowed.iter().any(|entry| {
        let entry = entry.to_ascii_lowercase();
        match entry.strip_prefix('.') {
            Some(suffix) => host.len() > suffix.len() && host.ends_with(&entry),
            None => host == entry,
        }
    })
}

/// The `host` of a `CONNECT host:443 HTTP/1.1` request line; `None` for
/// any other method, port or form.
fn target(head: &str) -> Option<&str> {
    let line = head.lines().next()?;
    let mut parts = line.split(' ');
    let (method, authority, version) = (parts.next()?, parts.next()?, parts.next()?);
    if method != "CONNECT" || !version.starts_with("HTTP/1.") || parts.next().is_some() {
        return None;
    }
    let host = authority.strip_suffix(":443")?;
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    valid.then_some(host)
}

pub struct VendorProxy {
    task: tokio::task::JoinHandle<()>,
    port: u16,
}
impl Drop for VendorProxy {
    fn drop(&mut self) {
        // Aborting the accept loop drops its tunnels' task set too.
        self.task.abort();
    }
}
impl VendorProxy {
    /// Serve tunnels to `hosts` until dropped; each refused host is sent
    /// once on `refused`.
    pub async fn start(hosts: Vec<String>, refused: mpsc::Sender<String>) -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let task = tokio::spawn(async move {
            let mut tunnels = tokio::task::JoinSet::new();
            let mut reported = std::collections::BTreeSet::new();
            let (report, mut reports) = mpsc::channel::<String>(16);
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            // A failed accept (such as too many open files)
                            // affects only that connection; keep serving.
                            continue;
                        };
                        if tunnels.len() >= TUNNEL_LIMIT {
                            // Dropping the stream refuses it.
                            continue;
                        }
                        tunnels.spawn(tunnel(stream, hosts.clone(), report.clone()));
                    }
                    Some(host) = reports.recv() => {
                        if reported.len() < 64 && reported.insert(host.clone()) {
                            // Reports are advisory: a full channel drops one.
                            refused.try_send(host).ignore();
                        }
                    }
                    Some(_) = tunnels.join_next(), if !tunnels.is_empty() => {}
                }
            }
        });
        Ok(Self { task, port })
    }
    pub fn port(&self) -> u16 {
        self.port
    }
}

/// One client connection: read its `CONNECT`, open the tunnel when the host
/// is allowed, then copy bytes both ways until either side closes. Failures
/// end only this connection; the client sees a status or a closed socket.
async fn tunnel(
    mut client: tokio::net::TcpStream,
    hosts: Vec<String>,
    report: mpsc::Sender<String>,
) {
    let Ok(Some(head)) = tokio::time::timeout(SETUP_TIMEOUT, read_head(&mut client)).await else {
        return;
    };
    // A client that went away cannot be told; each write below is the only
    // report there is.
    let Some(host) = target(&head) else {
        // Not a request this proxy serves; the client learns that much.
        client
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n")
            .await
            .ignore();
        return;
    };
    if !allowed(host, &hosts) {
        // Advisory, as above.
        report.try_send(host.to_owned()).ignore();
        client
            .write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n")
            .await
            .ignore();
        return;
    }
    // Only public addresses: a listed name that resolves to loopback or a
    // private network would reach a service no vendor host grant covers.
    // The checked addresses are the ones connected to, so a second lookup
    // cannot answer differently.
    let resolved = tokio::time::timeout(SETUP_TIMEOUT, tokio::net::lookup_host((host, 443))).await;
    let Ok(Ok(addresses)) = resolved else {
        client
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
            .await
            .ignore();
        return;
    };
    let addresses: Vec<_> = addresses.collect();
    if addresses.is_empty()
        || !addresses
            .iter()
            .all(|address| crate::network::public_address(address.ip()))
    {
        report.try_send(host.to_owned()).ignore();
        client
            .write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n")
            .await
            .ignore();
        return;
    }
    let upstream = tokio::time::timeout(
        SETUP_TIMEOUT,
        tokio::net::TcpStream::connect(addresses.as_slice()),
    )
    .await;
    let Ok(Ok(mut upstream)) = upstream else {
        client
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
            .await
            .ignore();
        return;
    };
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    // The tunnel ends when either side closes or fails; there is no one to
    // report a dropped TLS stream to but the client, which sees it closed.
    tokio::io::copy_bidirectional(&mut client, &mut upstream)
        .await
        .ignore();
}

/// The request head up to its blank line, or `None` when the client closes,
/// sends too much, or sends something other than text.
async fn read_head(client: &mut tokio::net::TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    // Byte by byte, so nothing after the head (the client's TLS hello) is
    // consumed before the tunnel opens.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= HEAD_LIMIT || client.read(&mut byte).await.ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    String::from_utf8(head).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    #[test]
    fn only_listed_hosts_and_subdomains_of_dotted_entries_are_allowed() {
        let list = hosts(&["api.example.test", ".vendor.test"]);
        assert!(allowed("api.example.test", &list));
        assert!(allowed("API.Example.Test.", &list));
        assert!(!allowed("evil.api.example.test", &list));
        assert!(allowed("a.vendor.test", &list));
        assert!(!allowed("vendor.test", &list));
        assert!(!allowed("evilvendor.test", &list));
        assert!(!allowed("other.test", &list));
    }

    #[test]
    fn only_connect_to_port_443_is_a_target() {
        assert_eq!(
            target("CONNECT api.example.test:443 HTTP/1.1\r\nHost: x\r\n\r\n"),
            Some("api.example.test")
        );
        assert_eq!(target("CONNECT api.example.test:80 HTTP/1.1\r\n\r\n"), None);
        assert_eq!(
            target("GET http://api.example.test/ HTTP/1.1\r\n\r\n"),
            None
        );
        assert_eq!(target("CONNECT a b:443 HTTP/1.1\r\n\r\n"), None);
        assert_eq!(target("CONNECT 127.0.0.1@x:443 HTTP/1.1\r\n\r\n"), None);
    }

    async fn request(port: u16, line: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream.write_all(line.as_bytes()).await.unwrap();
        let mut reply = vec![0u8; 64];
        let read = stream.read(&mut reply).await.unwrap();
        String::from_utf8_lossy(&reply[..read]).into_owned()
    }

    #[tokio::test]
    async fn a_listed_name_for_a_private_address_is_refused() {
        let (sender, mut refused) = mpsc::channel(4);
        // Resolved from the hosts file, without the network.
        let proxy = VendorProxy::start(vec!["localhost".into()], sender)
            .await
            .unwrap();
        let reply = request(proxy.port(), "CONNECT localhost:443 HTTP/1.1\r\n\r\n").await;
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
        assert_eq!(refused.recv().await.as_deref(), Some("localhost"));
    }

    #[tokio::test]
    async fn a_refused_host_is_answered_403_and_reported_once() {
        let (sender, mut refused) = mpsc::channel(4);
        let allowed_host = format!("{}.test", uuid::Uuid::new_v4().simple());
        let refused_host = format!("{}.test", uuid::Uuid::new_v4().simple());
        let proxy = VendorProxy::start(vec![allowed_host], sender)
            .await
            .unwrap();
        for _ in 0..2 {
            let reply = request(
                proxy.port(),
                &format!("CONNECT {refused_host}:443 HTTP/1.1\r\n\r\n"),
            )
            .await;
            assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
        }
        assert_eq!(refused.recv().await.as_deref(), Some(refused_host.as_str()));
        assert!(refused.try_recv().is_err());
        let reply = request(proxy.port(), "GET / HTTP/1.1\r\n\r\n").await;
        assert!(reply.starts_with("HTTP/1.1 405"), "{reply}");
    }
}
