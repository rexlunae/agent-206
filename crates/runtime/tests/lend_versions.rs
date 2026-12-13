//! A gateway lends only through a broker that refuses a second lease of a
//! credential to one agent for one ticket (AGT-093).
#![cfg(unix)]

use a206_broker::{BrokerError, InvalidRequest, Reply, Request};
use a206_runtime::provider::{self, ProviderError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn a_lend_is_never_sent_to_a_broker_that_would_lend_twice() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("vault")).unwrap();
    let listener = tokio::net::UnixListener::bind(a206_broker::socket_path(dir.path())).unwrap();
    let older = a206_broker::ALREADY_LENT_VERSION - 1;
    let broker = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut decoder = a206_protocol::Decoder::default();
        let mut bytes = vec![0; 8192];
        let mut seen = vec![];
        loop {
            let count = stream.read(&mut bytes).await.unwrap();
            if count == 0 {
                return seen;
            }
            let requests: Vec<a206_protocol::Request<Request>> =
                decoder.feed(&bytes[..count]).unwrap();
            for request in requests {
                let reply = match &request.body {
                    Request::Hello { version, .. } if *version == older => Reply::Ok,
                    Request::Hello { .. } => {
                        Reply::Error(BrokerError::Invalid(InvalidRequest::UnsupportedVersion))
                    }
                    Request::GatewayAuth { .. } => Reply::Ok,
                    _ => Reply::Error(BrokerError::Forbidden),
                };
                seen.push(match request.body {
                    Request::Hello { .. } => "hello",
                    Request::GatewayAuth { .. } => "pair",
                    Request::Lend { .. } => "lend",
                    _ => "other",
                });
                let frame = a206_protocol::encode(&a206_protocol::Response {
                    id: request.id,
                    body: reply,
                })
                .unwrap();
                stream.write_all(&frame).await.unwrap();
            }
        }
    });
    let pairing = a206_core::BrokerPairing::new(uuid::Uuid::new_v4().to_string());
    let terms = a206_vault::LeaseTerms {
        credential: uuid::Uuid::new_v4().to_string(),
        recipient: "coder".into(),
        ticket: uuid::Uuid::new_v4(),
        destinations: vec!["https://example.test".into()],
        expires_at: a206_vault::unix_now() + 3600,
        max_uses: None,
        business_case: "run the ticket's check".into(),
    };
    let sent = provider::lend(
        dir.path(),
        Some(&pairing),
        "lead".into(),
        terms,
        uuid::Uuid::new_v4(),
    )
    .await;
    assert!(matches!(sent, Err(ProviderError::BrokerTooOld)), "{sent:?}");
    let seen = broker.await.unwrap();
    assert!(seen.contains(&"pair"), "{seen:?}");
    assert!(!seen.contains(&"lend"), "{seen:?}");
}
