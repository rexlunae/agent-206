//! Credentials agents own (AUTH-091, AUTH-095): disabling or deleting an
//! agent disables what it owns in the vault first, and a vault that cannot
//! answer leaves the agent as it was. Every identifier and value is
//! generated at runtime.
#![cfg(unix)]
mod support;

use a206_broker::{Reply as BrokerReply, Request as BrokerRequest, WireSecret, WireValue};
use a206_core::{agents::*, *};
use std::time::Duration;
use support::*;

type Gateway = a206_runtime::gateway::Gateway;

/// An unlocked broker in a new profile, with the user's connection (which
/// holds step-up, having created the vault) and a gateway pairing.
async fn broker() -> (tempfile::TempDir, a206_broker::Client, BrokerPairing) {
    let dir = tempfile::tempdir().unwrap();
    let serving = dir.path().to_owned();
    // Detached: the broker lives as long as the test's runtime.
    tokio::spawn(async move { a206_broker::serve(&serving).await.unwrap() });
    let mut user = loop {
        match a206_broker::Client::connect(dir.path(), a206_broker::Role::User).await {
            Ok(client) => break client,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };
    user.call(BrokerRequest::Unlock {
        password: WireSecret::new(nonce()),
        totp: None,
        create: true,
    })
    .await
    .unwrap();
    let BrokerReply::GatewayPairing { token } =
        user.call(BrokerRequest::PairGateway).await.unwrap()
    else {
        panic!("expected a pairing");
    };
    (dir, user, BrokerPairing::new(token.expose().to_owned()))
}

/// A credential the user stores and gives to `owner`.
async fn owned(user: &mut a206_broker::Client, owner: &str) -> String {
    let name = nonce();
    user.call(BrokerRequest::PutCredential {
        name: name.clone(),
        meta: a206_vault::CredentialMeta {
            label: name.clone(),
            kind: a206_vault::CredentialKind::ApiKey,
            policy: a206_vault::AccessPolicy::Always,
            description: None,
            disabled: false,
            destinations: vec![],
        },
        value: WireValue::Single(WireSecret::new(nonce())),
        replace: false,
    })
    .await
    .unwrap();
    user.call(BrokerRequest::SetOwner {
        name: name.clone(),
        owner: Some(owner.to_owned()),
    })
    .await
    .unwrap();
    name
}

async fn disabled(user: &mut a206_broker::Client, name: &str) -> bool {
    match user.call(BrokerRequest::Credentials).await.unwrap() {
        BrokerReply::Credentials { typed, .. } => {
            typed
                .into_iter()
                .find(|(n, _)| n == name)
                .unwrap()
                .1
                .disabled
        }
        other => panic!("unexpected {other:?}"),
    }
}

fn draft(id: &str, disabled: bool) -> AgentDraft {
    AgentDraft {
        id: id.to_owned(),
        name: nonce(),
        role: nonce(),
        personality: None,
        function: Function::Research,
        instructions: String::new(),
        model: None,
        helper_models: vec![],
        capabilities: None,
        everywhere: Default::default(),
        tool_permissions: Default::default(),
        routes: vec![],
        reviewers: vec![],
        skills: vec![],
        max_active: 1,
        effort: None,
        accepts_from: vec![],
        avatar: None,
        disabled,
    }
}

async fn digest(gateway: &Gateway, id: &str) -> String {
    let Reply::Agent(found) = request(gateway, Command::Agent { id: id.to_owned() }).await else {
        panic!("no agent {id}");
    };
    found.digest
}

async fn save(gateway: &Gateway, id: &str, disabled: bool, expected: Option<String>) -> Reply {
    request(
        gateway,
        Command::SaveAgent {
            draft: draft(id, disabled),
            expected_digest: expected,
        },
    )
    .await
}

#[tokio::test]
async fn disabling_or_deleting_an_agent_disables_what_it_owns_first() {
    let (state, mut user, pairing) = broker().await;
    let gateway = Gateway::open(state.path()).unwrap();
    assert_eq!(
        request(&gateway, Command::PairBroker { pairing }).await,
        Reply::Ok
    );
    let (paused, deleted) = (
        format!("a{}", &nonce()[..12]),
        format!("a{}", &nonce()[..12]),
    );
    for id in [&paused, &deleted] {
        assert_eq!(save(&gateway, id, false, None).await, Reply::Ok);
    }
    let paused_own = owned(&mut user, &paused).await;
    let deleted_own = owned(&mut user, &deleted).await;

    // A disable or delete the gateway refuses for its own reasons (here a
    // stale version) leaves what the agent owns as it was.
    let stale = nonce();
    let refused = save(&gateway, &paused, true, Some(stale.clone())).await;
    assert!(matches!(refused, Reply::Error(_)), "{refused:?}");
    let refused = request(
        &gateway,
        Command::DeleteAgent {
            id: deleted.clone(),
            expected_digest: stale,
        },
    )
    .await;
    assert!(matches!(refused, Reply::Error(_)), "{refused:?}");
    assert!(!disabled(&mut user, &paused_own).await);
    assert!(!disabled(&mut user, &deleted_own).await);
    match user.call(BrokerRequest::Owners).await.unwrap() {
        BrokerReply::Owners(owners) => assert_eq!(owners.len(), 2),
        other => panic!("unexpected {other:?}"),
    }

    // Disabling an agent disables what it owns, and only that.
    let expected = digest(&gateway, &paused).await;
    assert_eq!(
        save(&gateway, &paused, true, Some(expected)).await,
        Reply::Ok
    );
    assert!(disabled(&mut user, &paused_own).await);
    assert!(!disabled(&mut user, &deleted_own).await);
    // The user may enable it again while the agent stays disabled: saving
    // the disabled agent again does not undo that.
    user.call(BrokerRequest::UpdateCredential {
        name: paused_own.clone(),
        policy: None,
        disabled: Some(false),
        destinations: None,
    })
    .await
    .unwrap();
    let expected = digest(&gateway, &paused).await;
    assert_eq!(
        save(&gateway, &paused, true, Some(expected)).await,
        Reply::Ok
    );
    assert!(!disabled(&mut user, &paused_own).await);

    // Deleting an agent disables what it owns, before the agent goes.
    let expected = digest(&gateway, &deleted).await;
    assert_eq!(
        request(
            &gateway,
            Command::DeleteAgent {
                id: deleted.clone(),
                expected_digest: expected,
            },
        )
        .await,
        Reply::Ok
    );
    assert!(disabled(&mut user, &deleted_own).await);
    // and gives it to the user, never deleting it.
    match user.call(BrokerRequest::Owners).await.unwrap() {
        BrokerReply::Owners(owners) => {
            assert_eq!(owners.get(&paused_own), Some(&paused));
            assert!(!owners.contains_key(&deleted_own));
        }
        other => panic!("unexpected {other:?}"),
    }

    // A vault that cannot answer refuses the change: the agent stays as
    // it was, enabled and present.
    user.call(BrokerRequest::Lock).await.unwrap();
    let expected = digest(&gateway, &paused).await;
    // Enabling needs no vault.
    let enabled = save(&gateway, &paused, false, Some(expected.clone())).await;
    assert_eq!(enabled, Reply::Ok);
    let expected = digest(&gateway, &paused).await;
    let refused = save(&gateway, &paused, true, Some(expected.clone())).await;
    assert!(matches!(refused, Reply::Error(_)), "{refused:?}");
    let refused = request(
        &gateway,
        Command::DeleteAgent {
            id: paused.clone(),
            expected_digest: expected.clone(),
        },
    )
    .await;
    assert!(matches!(refused, Reply::Error(_)), "{refused:?}");
    assert_eq!(digest(&gateway, &paused).await, expected);
}
