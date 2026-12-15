#![cfg(unix)]
//! Sealed environments through the real main broker, with each
//! environment's broker started in process on its private pipe.
use a206_broker::*;
use a206_vault::{AccessPolicy, CredentialKind, CredentialMeta, EnvironmentDraft};
use std::{path::Path, time::Duration};

fn random() -> String {
    uuid::Uuid::new_v4().to_string()
}

async fn ready(root: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if Client::connect(root, Role::User).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("broker did not become ready");
}

async fn start() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let serving = root.clone();
    tokio::spawn(async move {
        serve_with(&serving, Box::new(InProcessLauncher))
            .await
            .unwrap()
    });
    ready(&root).await;
    (dir, root)
}

/// A user connection on a new, unlocked main vault, stepped up.
async fn unlocked(root: &Path) -> (Client, String) {
    let password = random();
    let mut user = Client::connect(root, Role::User).await.unwrap();
    user.call(Request::Unlock {
        password: WireSecret::new(password.clone()),
        totp: None,
        create: true,
    })
    .await
    .unwrap();
    (user, password)
}

fn denied(result: Result<Reply, ClientError>) -> BrokerError {
    match result {
        Err(ClientError::Broker(error)) => error,
        other => panic!("expected a broker error, got {other:?}"),
    }
}

/// The replies to `bodies` from a user connection greeting at `version`.
async fn user_at(root: &Path, version: u16, bodies: Vec<Request>) -> Vec<Reply> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::UnixStream::connect(socket_path(root))
        .await
        .unwrap();
    let mut decoder = a206_protocol::Decoder::default();
    let mut bytes = vec![0; 8192];
    let mut replies = vec![];
    let hello = Request::Hello {
        role: Role::User,
        version,
    };
    for body in std::iter::once(hello).chain(bodies) {
        let frame = a206_protocol::encode(&a206_protocol::Request {
            id: uuid::Uuid::new_v4(),
            body,
        })
        .unwrap();
        stream.write_all(&frame).await.unwrap();
        let reply = loop {
            let count = stream.read(&mut bytes).await.unwrap();
            assert_ne!(count, 0);
            let decoded: Vec<a206_protocol::Response<Reply>> =
                decoder.feed(&bytes[..count]).unwrap();
            if let Some(reply) = decoded.into_iter().next() {
                break reply.body;
            }
        };
        replies.push(reply);
    }
    replies.remove(0);
    replies
}

fn draft(name: &str) -> EnvironmentDraft {
    EnvironmentDraft::new(name, "lock", "violet")
}

async fn create(user: &mut Client, name: &str) -> a206_vault::EnvironmentRecord {
    match user
        .call(Request::CreateEnvironment { draft: draft(name) })
        .await
        .unwrap()
    {
        Reply::Environment(record) => record,
        other => panic!("unexpected {other:?}"),
    }
}

async fn list(user: &mut Client) -> Vec<a206_vault::EnvironmentState> {
    match user.call(Request::Environments).await.unwrap() {
        Reply::Environments(list) => list,
        other => panic!("unexpected {other:?}"),
    }
}

async fn unlock_environment(user: &mut Client, id: uuid::Uuid) -> WireSecret {
    match user.call(Request::UnlockEnvironment { id }).await.unwrap() {
        Reply::EnvironmentPairing { token } => token,
        other => panic!("unexpected {other:?}"),
    }
}

/// Wait until the environment's broker has ended (its socket is gone or
/// refuses), as it must once its pipe closes.
async fn ended(root: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match Client::connect(root, Role::User).await {
                Err(_) => break,
                Ok(mut client) => {
                    if client.call(Request::Status).await.is_err() {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the environment's broker kept serving after it was locked");
}

/// ENV-010, ENV-011, ENV-012, ENV-013, ENV-020: environments are created
/// and unlocked only after step-up; the unlock starts the environment's own
/// broker, opened with its key, whose pairing lets only its gateway in.
#[tokio::test(flavor = "multi_thread")]
async fn unlocking_starts_a_sealed_broker_for_that_environment() {
    let (_dir, root) = start().await;
    let (mut user, _) = unlocked(&root).await;
    // A fresh connection has no step-up.
    let mut plain = Client::connect(&root, Role::User).await.unwrap();
    assert_eq!(
        denied(
            plain
                .call(Request::CreateEnvironment { draft: draft("A") })
                .await
        ),
        BrokerError::StepUpRequired
    );
    let a = create(&mut user, "Alpha").await;
    let b = create(&mut user, "Beta").await;
    assert_eq!(
        denied(plain.call(Request::UnlockEnvironment { id: a.id }).await),
        BrokerError::StepUpRequired
    );
    let names: Vec<_> = list(&mut plain)
        .await
        .into_iter()
        .map(|e| (e.record.draft.name, e.unlocked))
        .collect();
    assert_eq!(names, [("Alpha".into(), false), ("Beta".into(), false)]);

    let token = unlock_environment(&mut user, a.id).await;
    let a_root = environment_root(&root, a.id);
    let states = list(&mut user).await;
    assert!(states.iter().any(|e| e.record.id == a.id && e.unlocked));
    assert!(states.iter().any(|e| e.record.id == b.id && !e.unlocked));
    // The environment's directory is named by its id alone (ENV-002).
    assert!(a_root.join("vault").join("secrets.json").exists());
    // It is marked, so an unsealed gateway refuses to start there (ENV-003).
    assert!(a_root.join(a206_broker::ENVIRONMENT_MARKER).exists());
    assert!(!environment_root(&root, b.id).exists());

    let mut inside = Client::connect(&a_root, Role::User).await.unwrap();
    match inside.call(Request::Status).await.unwrap() {
        Reply::Status(status) => assert!(status.exists && status.unlocked),
        other => panic!("unexpected {other:?}"),
    }
    // Only the main broker opens or pairs it, and environments do not nest.
    for request in [
        Request::Unlock {
            password: WireSecret::new(random()),
            totp: None,
            create: true,
        },
        Request::StepUp {
            password: Some(WireSecret::new(random())),
            totp: None,
        },
        Request::PairGateway,
        Request::Environments,
        Request::CreateEnvironment {
            draft: draft("Nested"),
        },
    ] {
        assert_eq!(
            denied(inside.call(request).await),
            BrokerError::Environment(EnvironmentFailure::Sealed)
        );
    }
    // The pairing works on the environment's broker, not the main one.
    let mut main_gateway = Client::connect(&root, Role::Gateway).await.unwrap();
    assert_eq!(
        denied(
            main_gateway
                .call(Request::GatewayAuth {
                    token: WireSecret::new(token.expose().to_owned())
                })
                .await
        ),
        BrokerError::GatewayNotPaired
    );
    let mut gateway = Client::connect(&a_root, Role::Gateway).await.unwrap();
    // ENV-013: the store key goes only to the environment's paired gateway.
    assert_eq!(
        denied(gateway.call(Request::StoreKey).await),
        BrokerError::GatewayNotPaired
    );
    assert_eq!(
        denied(inside.call(Request::StoreKey).await),
        BrokerError::Forbidden
    );
    assert_eq!(
        denied(main_gateway.call(Request::StoreKey).await),
        BrokerError::Forbidden
    );
    gateway.call(Request::GatewayAuth { token }).await.unwrap();
    let store_key = match gateway.call(Request::StoreKey).await.unwrap() {
        Reply::StoreKey { key } => key.expose().to_owned(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(store_key.len(), 64);
    // Asking again while unlocked gives a new pairing, from the same broker.
    let again = unlock_environment(&mut user, a.id).await;
    let mut second = Client::connect(&a_root, Role::Gateway).await.unwrap();
    drop(gateway);
    second
        .call(Request::GatewayAuth { token: again })
        .await
        .unwrap();
    // The same key every time: it is kept in the environment's vault.
    match second.call(Request::StoreKey).await.unwrap() {
        Reply::StoreKey { key } => assert_eq!(key.expose(), store_key),
        other => panic!("unexpected {other:?}"),
    }
}

/// ENV-022, ENV-024: locking one environment, or the main vault, ends the
/// environment's broker; it unlocks again with the same vault.
#[tokio::test(flavor = "multi_thread")]
async fn locking_ends_environment_brokers() {
    let (_dir, root) = start().await;
    let (mut user, password) = unlocked(&root).await;
    let a = create(&mut user, "Alpha").await;
    let b = create(&mut user, "Beta").await;
    let a_root = environment_root(&root, a.id);
    let b_root = environment_root(&root, b.id);
    unlock_environment(&mut user, a.id).await;
    unlock_environment(&mut user, b.id).await;
    user.call(Request::LockEnvironment { id: a.id })
        .await
        .unwrap();
    ended(&a_root).await;
    assert!(Client::connect(&b_root, Role::User).await.is_ok());
    let states = list(&mut user).await;
    assert!(states.iter().any(|e| e.record.id == a.id && !e.unlocked));
    assert!(states.iter().any(|e| e.record.id == b.id && e.unlocked));

    // It opens again with its key, and its vault is the same one.
    let created = std::fs::metadata(a_root.join("vault").join("secrets.json"))
        .unwrap()
        .modified()
        .unwrap();
    unlock_environment(&mut user, a.id).await;
    assert_eq!(
        std::fs::metadata(a_root.join("vault").join("secrets.json"))
            .unwrap()
            .modified()
            .unwrap(),
        created
    );

    // Locking the main vault locks every environment.
    user.call(Request::Lock).await.unwrap();
    ended(&a_root).await;
    ended(&b_root).await;
    user.call(Request::Unlock {
        password: WireSecret::new(password),
        totp: None,
        create: false,
    })
    .await
    .unwrap();
    assert!(list(&mut user).await.iter().all(|e| !e.unlocked));

    // So does locking them all at once.
    unlock_environment(&mut user, a.id).await;
    user.call(Request::LockEnvironments).await.unwrap();
    ended(&a_root).await;
}

/// ENV-016: deleting an environment needs step-up, locks it and forgets its
/// record and key before removing its directory.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_forgets_keys_and_removes_the_directory() {
    let (_dir, root) = start().await;
    let (mut user, _) = unlocked(&root).await;
    let a = create(&mut user, "Alpha").await;
    let a_root = environment_root(&root, a.id);
    unlock_environment(&mut user, a.id).await;
    let mut plain = Client::connect(&root, Role::User).await.unwrap();
    assert_eq!(
        denied(plain.call(Request::DeleteEnvironment { id: a.id }).await),
        BrokerError::StepUpRequired
    );
    user.call(Request::DeleteEnvironment { id: a.id })
        .await
        .unwrap();
    ended(&a_root).await;
    assert!(list(&mut user).await.is_empty());
    assert!(!a_root.exists());
    assert_eq!(
        denied(user.call(Request::UnlockEnvironment { id: a.id }).await),
        BrokerError::Environment(EnvironmentFailure::NotFound)
    );
}

/// ENV-032, ENV-041: drafts are checked, names are unique, and a client
/// greeting below version 38 is refused the requests.
#[tokio::test(flavor = "multi_thread")]
async fn drafts_names_and_versions() {
    let (_dir, root) = start().await;
    let (mut user, _) = unlocked(&root).await;
    let a = create(&mut user, "Alpha").await;
    assert_eq!(
        denied(
            user.call(Request::CreateEnvironment {
                draft: draft("alpha")
            })
            .await
        ),
        BrokerError::Environment(EnvironmentFailure::NameTaken)
    );
    assert_eq!(
        denied(
            user.call(Request::CreateEnvironment { draft: draft("") })
                .await
        ),
        BrokerError::Environment(EnvironmentFailure::Draft(a206_vault::DraftDefect::Name))
    );
    let mut renamed = draft("Gamma");
    renamed.lock_minutes = 30;
    match user
        .call(Request::UpdateEnvironment {
            id: a.id,
            draft: renamed.clone(),
        })
        .await
        .unwrap()
    {
        Reply::Environment(record) => assert_eq!(record.draft, renamed),
        other => panic!("unexpected {other:?}"),
    }
    let replies = user_at(&root, ENVIRONMENTS_VERSION - 1, vec![Request::Environments]).await;
    assert!(matches!(
        replies.as_slice(),
        [Reply::Error(BrokerError::Invalid(
            InvalidRequest::UnsupportedVersion
        ))]
    ));
}

/// ENV-021, ENV-023: an unlocked environment reports when it will lock;
/// input restarts the period, a locked one refuses input, and older
/// greetings neither see the time nor send input.
#[tokio::test(flavor = "multi_thread")]
async fn input_restarts_the_lock_period() {
    let (_dir, root) = start().await;
    let (mut user, _) = unlocked(&root).await;
    let record = create(&mut user, "Alpha").await;
    let id = record.id;
    let state = |states: Vec<a206_vault::EnvironmentState>| {
        states.into_iter().find(|e| e.record.id == id).unwrap()
    };
    assert_eq!(state(list(&mut user).await).locks_in, None);
    assert_eq!(
        denied(user.call(Request::EnvironmentInput { id }).await),
        BrokerError::Environment(EnvironmentFailure::Locked)
    );
    unlock_environment(&mut user, id).await;
    let period = u32::from(record.draft.lock_minutes) * 60;
    let left = state(list(&mut user).await).locks_in.unwrap();
    assert!(left <= period && left + 5 >= period, "{left}");
    user.call(Request::EnvironmentInput { id }).await.unwrap();

    // A shorter period applies at once.
    let mut shorter = record.draft.clone();
    shorter.lock_minutes = 1;
    user.call(Request::UpdateEnvironment { id, draft: shorter })
        .await
        .unwrap();
    assert!(state(list(&mut user).await).locks_in.unwrap() <= 60);

    let older = user_at(
        &root,
        INACTIVITY_VERSION - 1,
        vec![Request::Environments, Request::EnvironmentInput { id }],
    )
    .await;
    match older.as_slice() {
        [Reply::Environments(states), Reply::Error(error)] => {
            assert!(states.iter().all(|e| e.locks_in.is_none()));
            assert_eq!(
                *error,
                BrokerError::Invalid(InvalidRequest::UnsupportedVersion)
            );
        }
        other => panic!("unexpected {other:?}"),
    }

    user.call(Request::LockEnvironment { id }).await.unwrap();
    assert_eq!(
        denied(user.call(Request::EnvironmentInput { id }).await),
        BrokerError::Environment(EnvironmentFailure::Locked)
    );
}

/// ENV-015: the main broker vouches, once and briefly, for a user step-up
/// on an environment's own broker, so its own credentials can be added;
/// a token works once, only there, and only while the environment is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_vouched_step_up_lets_an_environment_hold_its_own_keys() {
    let (_dir, root) = start().await;
    let (mut user, _) = unlocked(&root).await;
    let record = create(&mut user, "Alpha").await;
    let id = record.id;
    assert_eq!(
        denied(user.call(Request::VouchEnvironment { id }).await),
        BrokerError::Environment(EnvironmentFailure::Locked)
    );
    unlock_environment(&mut user, id).await;
    let mut plain = Client::connect(&root, Role::User).await.unwrap();
    assert_eq!(
        denied(plain.call(Request::VouchEnvironment { id }).await),
        BrokerError::StepUpRequired
    );
    let vouch = |reply: Reply| match reply {
        Reply::EnvironmentVouch { token } => token,
        other => panic!("unexpected {other:?}"),
    };
    let token = vouch(user.call(Request::VouchEnvironment { id }).await.unwrap());
    let again = || WireSecret::new(token.expose().to_owned());
    // The main broker never takes a vouched token.
    assert_eq!(
        denied(user.call(Request::VouchedStepUp { token: again() }).await),
        BrokerError::Forbidden
    );

    let inner = environment_root(&root, id);
    let mut inside = Client::connect(&inner, Role::User).await.unwrap();
    let key = |name: &str| {
        Request::AddApiKey(ApiKeyInput {
            version: a206_vault_channel::CREDENTIALS_SCHEMA_VERSION,
            name: name.into(),
            label: random(),
            destinations: vec!["https://example.invalid".into()],
            value: WireSecret::new(random()),
        })
    };
    assert_eq!(
        denied(inside.call(key("before")).await),
        BrokerError::StepUpRequired
    );
    inside
        .call(Request::VouchedStepUp { token: again() })
        .await
        .unwrap();
    inside.call(key("inside")).await.unwrap();
    // Used once.
    let mut other = Client::connect(&inner, Role::User).await.unwrap();
    assert_eq!(
        denied(other.call(Request::VouchedStepUp { token: again() }).await),
        BrokerError::AuthenticationFailed
    );
    // A newer token replaces an unused older one.
    let older = vouch(user.call(Request::VouchEnvironment { id }).await.unwrap());
    let newer = vouch(user.call(Request::VouchEnvironment { id }).await.unwrap());
    assert_eq!(
        denied(other.call(Request::VouchedStepUp { token: older }).await),
        BrokerError::AuthenticationFailed
    );
    // A failed try spends the slot, so the newer token is gone too, and
    // failures count against the throttle.
    assert!(matches!(
        denied(other.call(Request::VouchedStepUp { token: newer }).await),
        BrokerError::AuthenticationFailed | BrokerError::LockedOut { .. }
    ));
}

/// An environment's directory is never served by an ordinary broker, which
/// would hold its lock and ask for a password nobody knows.
#[tokio::test]
async fn an_ordinary_broker_refuses_an_environment_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(ENVIRONMENT_MARKER), b"").unwrap();
    let error = serve(dir.path()).await.unwrap_err();
    assert!(error.to_string().contains("sealed environment"), "{error}");
    assert!(!socket_path(dir.path()).exists());
}

/// Starts environments in process, but only once `gate` opens.
struct Gated {
    gate: std::sync::Arc<std::sync::Barrier>,
}

impl Launcher for Gated {
    fn launch(&self, root: &Path) -> std::io::Result<Launched> {
        self.gate.wait();
        InProcessLauncher.launch(root)
    }
}

/// ENV-024: a main vault lock that comes while an environment is still
/// starting voids the unlock, so the environment never stays open past it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locking_while_an_environment_starts_voids_the_unlock() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
    let serving = root.clone();
    let launcher = Gated { gate: gate.clone() };
    tokio::spawn(async move { serve_with(&serving, Box::new(launcher)).await.unwrap() });
    ready(&root).await;
    let (mut user, password) = unlocked(&root).await;
    let record = create(&mut user, "Alpha").await;
    let id = record.id;
    let unlocking = tokio::spawn(async move {
        let result = user.call(Request::UnlockEnvironment { id }).await;
        (user, result)
    });
    // The unlock is under way, held at the launcher: lock the main vault.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut other = Client::connect(&root, Role::User).await.unwrap();
    other.call(Request::Lock).await.unwrap();
    tokio::task::spawn_blocking(move || gate.wait())
        .await
        .unwrap();
    let (_, result) = unlocking.await.unwrap();
    assert_eq!(denied(result), BrokerError::Locked);
    ended(&environment_root(&root, id)).await;
    other
        .call(Request::Unlock {
            password: WireSecret::new(password),
            totp: None,
            create: false,
        })
        .await
        .unwrap();
    assert!(list(&mut other).await.iter().all(|e| !e.unlocked));
}

/// A provider call to `url` with `credential`, marked shared or not.
fn shared_call(credential: &str, url: String, shared: bool) -> ProviderCall {
    ProviderCall {
        credential: credential.into(),
        method: HttpMethod::Get,
        url,
        auth: AuthScheme::Bearer,
        anthropic_version: None,
        body: None,
        // The environment's agents are not the main vault's to know.
        on_behalf: Some(UseFor {
            agent: "inside".into(),
            conversation: uuid::Uuid::new_v4(),
            ticket: None,
        }),
        shared,
        msgpack: MsgPack::Off,
    }
}

/// ENV-017: an environment's gateway lists the main profile's providers and
/// calls them through its own broker. The main broker attaches the key,
/// which the environment never holds, not even echoed in a reply, and only for a shared provider's own
/// credential and origin, while the environment stays unlocked.
#[tokio::test(flavor = "multi_thread")]
async fn an_environment_uses_the_main_providers_without_their_keys() {
    use axum::{Router, http::HeaderMap, routing::get};
    let app = Router::new().route(
        "/v1/echo",
        get(|headers: HeaderMap| async move {
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (_dir, root) = start().await;
    let (mut user, _) = unlocked(&root).await;
    let key = random();
    for (name, value) in [
        ("shared-key", key.clone()),
        ("private-key", random()),
        ("short-key", "data".into()),
    ] {
        user.call(Request::PutCredential {
            name: name.into(),
            meta: CredentialMeta {
                label: name.into(),
                kind: CredentialKind::ApiKey,
                policy: AccessPolicy::Always,
                description: None,
                disabled: false,
                destinations: vec![origin.clone()],
            },
            value: WireValue::Single(WireSecret::new(value)),
            replace: false,
        })
        .await
        .unwrap();
    }
    let provider = a206_core::ProviderConfig {
        id: uuid::Uuid::new_v4(),
        label: "Main AI".into(),
        base_url: format!("{origin}/v1"),
        credential: Some("shared-key".into()),
        api: Default::default(),
        shared: false,
    };
    #[derive(serde::Serialize)]
    struct Main<'a> {
        providers: &'a [a206_core::ProviderConfig],
    }
    // Before the main gateway lists its providers, its last settings save
    // stands in.
    let short = a206_core::ProviderConfig {
        id: uuid::Uuid::new_v4(),
        credential: Some("short-key".into()),
        ..provider.clone()
    };
    let both = [provider.clone(), short];
    std::fs::write(
        root.join("settings.toml"),
        toml::to_string(&Main { providers: &both }).unwrap(),
    )
    .unwrap();

    let environment = create(&mut user, "Alpha").await;
    let token = unlock_environment(&mut user, environment.id).await;
    let inside = environment_root(&root, environment.id);
    let mut gateway = Client::connect(&inside, Role::Gateway).await.unwrap();
    gateway.call(Request::GatewayAuth { token }).await.unwrap();

    match gateway.call(Request::SharedProviders).await.unwrap() {
        Reply::SharedProviders(providers) => assert_eq!(providers, both),
        other => panic!("unexpected {other:?}"),
    }
    let echo = format!("{origin}/v1/echo");
    match gateway
        .call(Request::Provider(shared_call(
            "shared-key",
            echo.clone(),
            true,
        )))
        .await
        .unwrap()
    {
        Reply::Provider { status, body, .. } => {
            assert_eq!(status, 200);
            assert_eq!(body, b"Bearer [redacted]".to_vec());
        }
        other => panic!("unexpected {other:?}"),
    }
    // Streamed the same way.
    let mut body = gateway
        .provider_stream(shared_call("shared-key", echo.clone(), true))
        .await
        .unwrap();
    assert_eq!(body.status(), 200);
    let mut streamed = vec![];
    while let Some(part) = body.next().await.unwrap() {
        streamed.extend(part);
    }

    assert_eq!(streamed, b"Bearer [redacted]".to_vec());
    // The environment's own vault holds no such credential.
    let own = ProviderCall {
        on_behalf: None,
        ..shared_call("shared-key", echo.clone(), false)
    };
    assert_eq!(
        denied(gateway.call(Request::Provider(own)).await),
        BrokerError::NotFound
    );
    // Only a shared provider's credential, and only for its own origin.
    assert_eq!(
        denied(
            gateway
                .call(Request::Provider(shared_call(
                    "private-key",
                    echo.clone(),
                    true
                )))
                .await
        ),
        BrokerError::Forbidden
    );
    assert_eq!(
        denied(
            gateway
                .call(Request::Provider(shared_call(
                    "shared-key",
                    "http://127.0.0.1:9/v1/echo".into(),
                    true
                )))
                .await
        ),
        BrokerError::Forbidden
    );

    // A key too short to remove safely from replies is not relayed.
    assert_eq!(
        denied(
            gateway
                .call(Request::Provider(shared_call(
                    "short-key",
                    echo.clone(),
                    true
                )))
                .await
        ),
        BrokerError::Environment(EnvironmentFailure::UnsharableKey)
    );
    // Once the main gateway lists its providers, that list alone counts.
    std::fs::write(
        root.join(SHARED_PROVIDERS_FILE),
        toml::to_string(&Main { providers: &[] }).unwrap(),
    )
    .unwrap();
    match gateway.call(Request::SharedProviders).await.unwrap() {
        Reply::SharedProviders(providers) => assert!(providers.is_empty()),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        denied(
            gateway
                .call(Request::Provider(shared_call(
                    "shared-key",
                    echo.clone(),
                    true
                )))
                .await
        ),
        BrokerError::Forbidden
    );
    // Once listed, a listing that is gone means none, never the settings.
    std::fs::write(root.join(SHARED_PROVIDERS_MARKER), b"").unwrap();
    std::fs::remove_file(root.join(SHARED_PROVIDERS_FILE)).unwrap();
    match gateway.call(Request::SharedProviders).await.unwrap() {
        Reply::SharedProviders(providers) => assert!(providers.is_empty()),
        other => panic!("unexpected {other:?}"),
    }

    // On the main broker, a relay needs the token sent over the pipe, and an
    // unrelayed gateway connection may not list or call shared providers.
    let mut outside = Client::connect(&root, Role::Gateway).await.unwrap();
    assert_eq!(
        denied(
            outside
                .call(Request::EnvironmentRelay {
                    environment: environment.id,
                    token: WireSecret::new(random()),
                })
                .await
        ),
        BrokerError::Forbidden
    );
    assert_eq!(
        denied(outside.call(Request::SharedProviders).await),
        BrokerError::Forbidden
    );
    // The user's connection may not either.
    assert_eq!(
        denied(user.call(Request::SharedProviders).await),
        BrokerError::Forbidden
    );

    // Locked, the environment's broker ends and nothing reaches the keys.
    user.call(Request::LockEnvironment { id: environment.id })
        .await
        .unwrap();
    ended(&inside).await;
}
