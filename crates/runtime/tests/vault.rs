#![cfg(unix)]
//! Shared vault operations against a real broker (and gateway) in a temporary
//! profile. Brokers run in-process: the test binary is not `agent206`, so
//! nothing here may fall back to spawning one.
use a206_broker::{BrokerError, ClientError, Reply, Request, WireSecret};
use a206_core::ErrorKind;
use a206_runtime::vault::{self, Session, VaultError};
use std::{path::Path, time::Duration};

async fn wait_for(path: &Path) {
    for _ in 0..500 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{} never appeared", path.display());
}

async fn start_broker() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    tokio::spawn(async move { a206_broker::serve(&root).await.unwrap() });
    wait_for(&a206_broker::socket_path(dir.path())).await;
    dir
}

fn create(password: &str) -> Request {
    Request::Unlock {
        password: WireSecret::new(password.to_owned()),
        totp: None,
        create: true,
    }
}

#[tokio::test]
async fn feature_minimum_refuses_before_mutation_without_losing_connection_authentication() {
    let dir = start_broker().await;
    let session = Session::open(dir.path().to_owned());
    session
        .call(create(&uuid::Uuid::new_v4().to_string()))
        .await
        .unwrap();
    let before = session.status().await.unwrap();
    assert_eq!(before.agent_access, Some(false));
    assert!(before.step_up_active);
    let offered = a206_broker::BROKER_VERSION;
    let required = offered + 1;
    let error = session
        .call_with_minimum(Request::SetAgentAccess { enabled: true }, required)
        .await
        .unwrap_err();
    assert!(
        matches!(error, VaultError::FeatureUnsupported { required: r, offered: o } if r == required && o == offered)
    );
    assert_eq!(
        a206_runtime::error::report(&error).kind,
        ErrorKind::Unavailable
    );
    let unchanged = session.status().await.unwrap();
    assert_eq!(unchanged.agent_access, Some(false));
    assert!(unchanged.step_up_active);
    // An exactly supported capability is allowed on the same connection.
    session
        .call_with_minimum(Request::SetAgentAccess { enabled: true }, offered)
        .await
        .unwrap();
    assert_eq!(session.status().await.unwrap().agent_access, Some(true));
    // The old native operation is still supported through the ordinary path.
    session
        .call(Request::SetAgentAccess { enabled: false })
        .await
        .unwrap();
    assert_eq!(session.status().await.unwrap().agent_access, Some(false));
}

#[tokio::test]
async fn sessions_report_state_and_keep_step_up_per_connection() {
    let dir = start_broker().await;
    let mut direct = vault::connect(dir.path()).await.unwrap();
    let before = vault::status(&mut direct).await.unwrap();
    assert!(!before.exists && !before.unlocked);
    assert_eq!(before.totp_enrolled, None);

    let session = Session::open(dir.path().to_owned());
    let password = uuid::Uuid::new_v4().to_string();
    session.call(create(&password)).await.unwrap();
    let after = session.status().await.unwrap();
    assert!(after.exists && after.unlocked);
    assert_eq!(after.totp_enrolled, Some(false));
    // The unlock's step-up belongs to the session's own connection.
    assert!(after.step_up_active);
    assert!(!vault::status(&mut direct).await.unwrap().step_up_active);
    let other = Session::open(dir.path().to_owned());
    assert!(!other.status().await.unwrap().step_up_active);

    // A broker refusal reaches the caller typed, and the session stays usable.
    let wrong = other
        .call(Request::StepUp {
            password: Some(WireSecret::new(uuid::Uuid::new_v4().to_string())),
            totp: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        wrong,
        VaultError::Broker(ClientError::Broker(BrokerError::AuthenticationFailed))
    ));
    assert_eq!(
        a206_runtime::error::report(&wrong).kind,
        ErrorKind::PermissionDenied
    );
    other
        .call(Request::StepUp {
            password: Some(WireSecret::new(password)),
            totp: None,
        })
        .await
        .unwrap();
    assert!(other.status().await.unwrap().step_up_active);

    session.call(Request::Lock).await.unwrap();
    let locked = other.status().await.unwrap();
    assert!(locked.exists && !locked.unlocked && !locked.step_up_active);
}

#[tokio::test]
async fn pairing_reaches_the_running_gateway_only_with_step_up() {
    let dir = start_broker().await;
    let root = dir.path().to_owned();
    let session = Session::open(root.clone());
    session
        .call(create(&uuid::Uuid::new_v4().to_string()))
        .await
        .unwrap();

    // No gateway yet: nothing is paired, and a strict pairing says why.
    assert!(!vault::gateway_running(&root).await);
    assert!(!session.pair_if_running().await.unwrap());
    let offline = session.pair_gateway().await.unwrap_err();
    assert!(matches!(offline, VaultError::Gateway(_)), "{offline:?}");
    assert_eq!(
        a206_runtime::error::report(&offline).kind,
        ErrorKind::Unavailable
    );

    let serving = root.clone();
    let gateway = tokio::spawn(async move { a206_runtime::service::daemon(&serving, true).await });
    wait_for(&root.join("gateway.sock")).await;
    assert!(vault::gateway_running(&root).await);
    assert!(session.pair_if_running().await.unwrap());

    // A connection without step-up cannot mint a pairing.
    let fresh = Session::open(root.clone());
    let refused = fresh.pair_gateway().await.unwrap_err();
    assert!(
        matches!(
            refused,
            VaultError::Broker(ClientError::Broker(BrokerError::StepUpRequired))
        ),
        "{refused:?}"
    );
    gateway.abort();
}

/// A broker from another protocol version is named as such, with the
/// recovery, instead of being replaced by a second broker.
#[tokio::test]
async fn an_incompatible_broker_is_reported_with_its_recovery() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("vault")).unwrap();
    let listener = tokio::net::UnixListener::bind(a206_broker::socket_path(dir.path())).unwrap();
    let old = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut decoder = a206_protocol::Decoder::default();
        let mut bytes = vec![0; 8192];
        loop {
            let count = stream.read(&mut bytes).await.unwrap();
            let requests: Vec<a206_protocol::Request<Request>> =
                decoder.feed(&bytes[..count]).unwrap();
            if let Some(hello) = requests.into_iter().next() {
                let reply = a206_protocol::Response {
                    id: hello.id,
                    body: Reply::Error(BrokerError::Invalid(
                        a206_broker::InvalidRequest::UnsupportedVersion,
                    )),
                };
                stream
                    .write_all(&a206_protocol::encode(&reply).unwrap())
                    .await
                    .unwrap();
                return;
            }
        }
    });
    let error = match vault::connect(dir.path()).await {
        Ok(_) => panic!("connected to an incompatible broker"),
        Err(error) => error,
    };
    assert!(matches!(error, VaultError::VersionMismatch(_)), "{error:?}");
    let report = a206_runtime::error::report(&error);
    assert_eq!(report.kind, ErrorKind::Unavailable);
    assert!(report.message.contains("agent206 vault stop"), "{report:?}");
    assert!(report.causes().next().is_some(), "{report:?}");
    old.await.unwrap();
}

#[tokio::test]
async fn legacy_enrollment_cancel_closes_without_sending_an_unknown_opcode() {
    for version in [7, 8, 9] {
        legacy_cancel(version).await;
    }
}

async fn legacy_cancel(version: u16) {
    let (dir, broker) = greets_only(version, 2);
    let session = Session::open(dir.path().to_owned());
    for _ in 0..2 {
        assert!(matches!(
            session.call(Request::CancelTotp).await.unwrap(),
            Reply::Ok
        ));
    }
    tokio::time::timeout(Duration::from_secs(5), broker)
        .await
        .unwrap()
        .unwrap();
}

/// ENV-021: a broker that would leave an idle environment open is not asked
/// to unlock one.
#[tokio::test]
async fn a_broker_that_locks_no_idle_environment_unlocks_none() {
    let version = a206_broker::INACTIVITY_VERSION - 1;
    let (dir, broker) = greets_only(version, 1);
    let session = Session::open(dir.path().to_owned());
    let error = session
        .unlock_environment(uuid::Uuid::new_v4())
        .await
        .unwrap_err();
    assert!(
        matches!(error, VaultError::FeatureUnsupported { offered, .. } if offered == version),
        "{error:?}"
    );
    drop(session);
    tokio::time::timeout(Duration::from_secs(5), broker)
        .await
        .unwrap()
        .unwrap();
}

/// A broker of `version` that agrees on it with each of `times` clients in
/// turn, and must be asked nothing else.
fn greets_only(version: u16, times: usize) -> (tempfile::TempDir, tokio::task::JoinHandle<()>) {
    use a206_broker::{InvalidRequest, Role};
    use a206_protocol::{Request as Frame, Response};
    use a206_runtime::transport::{read_frame, write_frame};
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("vault")).unwrap();
    let listener = tokio::net::UnixListener::bind(a206_broker::socket_path(dir.path())).unwrap();
    let broker = tokio::spawn(async move {
        for _ in 0..times {
            let (mut socket, _) = listener.accept().await.unwrap();
            for requested in (version..=a206_broker::BROKER_VERSION).rev() {
                let first = read_frame::<Frame<Request>>(&mut socket)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    first.body,
                    Request::Hello {
                        role: Role::User,
                        version: actual
                    } if actual == requested
                ));
                write_frame(
                    &mut socket,
                    &Response {
                        id: first.id,
                        body: if requested == version {
                            Reply::Ok
                        } else {
                            Reply::Error(BrokerError::Invalid(InvalidRequest::UnsupportedVersion))
                        },
                    },
                )
                .await
                .unwrap();
            }
            assert!(
                read_frame::<Frame<Request>>(&mut socket)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    });
    (dir, broker)
}
