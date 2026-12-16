//! A model searches the web with the bundled web extension's `web_search`:
//! the vault broker attaches each service's key, the model reads only the
//! results, and the tool needs the conversation's Web grant (D-24). Every
//! identifier, query, key and result is generated at runtime.
//!
//! The tool runs in the real extension worker, which the gateway starts as
//! `current_exe() ... extension-worker`: this binary has its own `main`
//! (`harness = false`) that serves that, and the sandbox helper, as the
//! `agent206` binary does (see `extension_tools.rs`).
mod support;

use a206_core::{web_search::*, *};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::*;

type Gateway = a206_runtime::gateway::Gateway;

type Test = fn() -> BoxFuture<'static, ()>;
const TESTS: &[(&str, Test)] = &[
    (
        "a_model_searches_through_the_broker_and_never_sees_the_keys",
        || Box::pin(a_model_searches_through_the_broker_and_never_sees_the_keys()),
    ),
    (
        "services_with_bad_endpoints_or_shared_names_are_refused",
        || Box::pin(services_with_bad_endpoints_or_shared_names_are_refused()),
    ),
];

fn main() -> std::process::ExitCode {
    if let Some(result) = a206_sandbox::dispatch() {
        return result.expect("sandbox helper could not report to the gateway");
    }
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "extension-worker") {
        a206_extensions::worker::serve(std::io::stdin(), std::io::stdout()).unwrap();
        return std::process::ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--list") {
        for (name, _) in TESTS {
            println!("{name}: test");
        }
        return std::process::ExitCode::SUCCESS;
    }
    let filter = args.iter().skip(1).find(|a| !a.starts_with('-'));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut ran = 0;
    for (name, test) in TESTS {
        if filter.is_some_and(|f| !name.contains(f.as_str())) {
            continue;
        }
        println!("test {name} ...");
        // A failing test panics, which fails this binary.
        runtime.block_on(test());
        println!("test {name} ... ok");
        ran += 1;
    }
    println!("test result: ok. {ran} passed");
    std::process::ExitCode::SUCCESS
}

/// Stand-ins for Brave Search and Exa that answer only their own key, with
/// one result naming the query, and record what each was asked.
#[derive(Clone)]
struct Services {
    brave_key: String,
    exa_key: String,
    asked: Arc<Mutex<Vec<String>>>,
}
fn result_url(query: &str) -> String {
    format!("https://{query}.example/page")
}
async fn serve(services: Services) -> String {
    let router = Router::new()
        .route(
            "/res/v1/web/search",
            get(
                |State(services): State<Services>,
                 headers: HeaderMap,
                 Query(query): Query<HashMap<String, String>>| async move {
                    if headers.get("x-subscription-token").and_then(|v| v.to_str().ok())
                        != Some(services.brave_key.as_str())
                    {
                        return Err(StatusCode::UNAUTHORIZED);
                    }
                    let q = query["q"].clone();
                    services.asked.lock().unwrap().push(q.clone());
                    Ok(Json(json!({"web": {"results": [
                        {"title": format!("<strong>{q}</strong>"), "url": result_url(&q), "description": q}
                    ]}})))
                },
            ),
        )
        .route(
            "/search",
            post(
                |State(services): State<Services>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    if headers.get("x-api-key").and_then(|v| v.to_str().ok())
                        != Some(services.exa_key.as_str())
                    {
                        return Err(StatusCode::FORBIDDEN);
                    }
                    let q = body["query"].as_str().unwrap().to_owned();
                    services.asked.lock().unwrap().push(q.clone());
                    Ok(Json(json!({"results": [{"title": q, "url": result_url(&q), "text": q}]})))
                },
            )
            // A SearXNG instance: no key, JSON only when asked for.
            .get(
                |State(services): State<Services>,
                 headers: HeaderMap,
                 Query(query): Query<HashMap<String, String>>| async move {
                    if headers.contains_key("authorization")
                        || query.get("format").map(String::as_str) != Some("json")
                    {
                        return Err(StatusCode::FORBIDDEN);
                    }
                    let q = query["q"].clone();
                    services.asked.lock().unwrap().push(q.clone());
                    Ok(Json(json!({"results": [{"title": q, "url": result_url(&q), "content": q}]})))
                },
            ),
        )
        .with_state(services);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    // Detached: the server lives as long as the test's runtime.
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    origin
}

/// An unlocked broker in a new profile holding `keys` as credentials bound
/// to `origin`; their names and a gateway pairing.
async fn broker(origin: &str, keys: &[&str]) -> (tempfile::TempDir, Vec<String>, BrokerPairing) {
    use a206_broker::*;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let serving = root.clone();
    // Detached: the broker lives as long as the test's runtime.
    tokio::spawn(async move { serve(&serving).await.unwrap() });
    let mut user = loop {
        match Client::connect(&root, Role::User).await {
            Ok(client) => break client,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };
    user.call(Request::Unlock {
        password: WireSecret::new(nonce()),
        totp: None,
        create: true,
    })
    .await
    .unwrap();
    let mut names = vec![];
    for key in keys {
        let name = nonce();
        user.call(Request::PutCredential {
            name: name.clone(),
            meta: a206_vault::CredentialMeta {
                label: name.clone(),
                kind: a206_vault::CredentialKind::ApiKey,
                policy: a206_vault::AccessPolicy::Always,
                description: None,
                disabled: false,
                destinations: vec![origin.to_owned()],
            },
            value: WireValue::Single(WireSecret::new((*key).to_owned())),
            replace: false,
        })
        .await
        .unwrap();
        names.push(name);
    }
    let Reply::GatewayPairing { token } = user.call(Request::PairGateway).await.unwrap() else {
        panic!("expected a pairing");
    };
    (dir, names, BrokerPairing::new(token.expose().to_owned()))
}

async fn ok(gateway: &Gateway, command: Command) {
    let reply = request(gateway, command).await;
    assert!(matches!(reply, Reply::Ok | Reply::Thread(_)), "{reply:?}");
}

async fn a_model_searches_through_the_broker_and_never_sees_the_keys() {
    let api = ProviderApi::OpenAi;
    let services = Services {
        brave_key: nonce(),
        exa_key: nonce(),
        asked: Arc::default(),
    };
    let origin = serve(services.clone()).await;
    let wrong = nonce();
    let (state, names, pairing) =
        broker(&origin, &[&services.brave_key, &services.exa_key, &wrong]).await;
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, mut requests) = connect(&gateway, api).await;
    let tool = &a206_runtime::extension_tools::tool_name("agent206.web", "web_search");

    let Reply::Thread(thread) = request(
        &gateway,
        Command::CreateThread {
            title: nonce(),
            mode: Mode::Research,
        },
    )
    .await
    else {
        panic!("thread created");
    };
    let thread = thread.id;
    ok(
        &gateway,
        Command::ConfigureThread {
            id: thread,
            mode: Mode::Research,
            model: Some(model),
            subagent_models: Default::default(),
        },
    )
    .await;
    ok(
        &gateway,
        Command::SetToolPermission {
            thread,
            tool: tool.into(),
            permission: Some(ToolPermission::Allow),
        },
    )
    .await;
    ok(&gateway, Command::PairBroker { pairing }).await;

    // With no search service the tool is offered, and a call says where the
    // user adds one.
    let task = send(&gateway, thread);
    let first = next_request(&mut requests).await;
    assert!(offered(api, &first.body).contains(&tool.to_owned()));
    let unconfigured = Call::new(tool, json!({"query": nonce()}));
    first
        .respond(calls_response(
            api,
            std::slice::from_ref(&unconfigured),
            &nonce(),
        ))
        .await;
    let second = next_request(&mut requests).await;
    let said = result_for(api, &second.body, &unconfigured.id).unwrap();
    assert!(said.contains("Connections"), "{said}");
    second.respond(text_response(api, &nonce())).await;
    let done = finished(task).await;
    let failed = calls_of(&done);
    assert_eq!(failed[0].state, ToolCallState::Failed);
    assert_eq!(error_kind(&failed[0]), ErrorKind::NotFound);

    let (brave, exa, refused, searxng) = (nonce(), nonce(), nonce(), nonce());
    let mut settings = gateway.snapshot().unwrap().settings;
    settings.search_services = vec![
        SearchConfig {
            base_url: format!("{origin}/res/v1"),
            ..SearchConfig::new(brave.clone(), SearchApi::Brave, names[0].clone())
        },
        SearchConfig {
            base_url: origin.clone(),
            ..SearchConfig::new(exa.clone(), SearchApi::Exa, names[1].clone())
        },
        SearchConfig {
            base_url: origin.clone(),
            ..SearchConfig::new(refused.clone(), SearchApi::Exa, names[2].clone())
        },
        // Keyless: the gateway asks it directly, with no credential.
        SearchConfig {
            base_url: origin.clone(),
            ..SearchConfig::new(searxng.clone(), SearchApi::SearXng, String::new())
        },
    ];
    ok(&gateway, Command::SaveSettings(Box::new(settings))).await;

    // A service alone is not enough: Research grants the web by default,
    // and once the user takes that grant away nothing is offered.
    ok(
        &gateway,
        Command::SetBackend {
            thread,
            backend: CodingBackend::Native,
            capabilities: Default::default(),
        },
    )
    .await;
    let task = send(&gateway, thread);
    let next = next_request(&mut requests).await;
    assert!(!offered(api, &next.body).contains(&tool.to_owned()));
    next.respond(text_response(api, &nonce())).await;
    finished(task).await;

    ok(
        &gateway,
        Command::SetBackend {
            thread,
            backend: CodingBackend::Native,
            // Web alone is enough: no network for anything else (D-24).
            capabilities: [Capability::Web].into(),
        },
    )
    .await;
    let task = send(&gateway, thread);
    let first = next_request(&mut requests).await;
    assert!(offered(api, &first.body).contains(&tool.to_owned()));
    // The schema names the configured services, so the model need not guess.
    let schema = first.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == *tool)
        .map(|t| t["function"]["parameters"]["properties"]["service"].clone())
        .unwrap();
    let names = schema["enum"].as_array().unwrap();
    for label in [&brave, &exa, &refused, &searxng] {
        assert!(names.contains(&json!(label)), "{schema}");
    }
    let mut seen = vec![first.body.to_string()];
    let (q1, q2, q3, q4) = (nonce(), nonce(), nonce(), nonce());
    let calls = [
        Call::new(tool, json!({"query": q1})),
        Call::new(tool, json!({"query": q2, "service": exa})),
        Call::new(tool, json!({"query": q3, "service": refused})),
        Call::new(tool, json!({"query": q4, "service": searxng})),
    ];
    first.respond(calls_response(api, &calls, &nonce())).await;
    let second = next_request(&mut requests).await;
    seen.push(second.body.to_string());
    let read = |call: &Call| {
        let text = result_for(api, &second.body, &call.id).unwrap();
        serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text))
    };
    // The first configured service answers when none is named, and Brave's
    // markup is gone from the title.
    let by_brave = read(&calls[0]);
    assert_eq!(by_brave["service"], brave);
    assert_eq!(by_brave["results"][0]["url"], result_url(&q1));
    assert_eq!(by_brave["results"][0]["title"], q1);
    let by_exa = read(&calls[1]);
    assert_eq!(by_exa["service"], exa);
    assert_eq!(by_exa["results"][0]["text"], q2);
    let by_searxng = read(&calls[3]);
    assert_eq!(by_searxng["service"], searxng);
    assert_eq!(by_searxng["results"][0]["snippet"], q4);
    second.respond(text_response(api, &nonce())).await;
    let done = finished(task).await;
    assert_eq!(done.state, RunState::Complete);

    // The service refused the third key: the call fails, naming why.
    let records = calls_of(&done);
    let failed = records.iter().find(|c| c.id == calls[2].id).unwrap();
    assert_eq!(failed.state, ToolCallState::Failed);
    assert_eq!(error_kind(failed), ErrorKind::PermissionDenied);
    let mut asked = services.asked.lock().unwrap().clone();
    asked.sort();
    let mut expected = vec![q1, q2, q4];
    expected.sort();
    assert_eq!(asked, expected);

    // No key reached the model.
    for body in &seen {
        for key in [&services.brave_key, &services.exa_key, &wrong] {
            assert!(!body.contains(key.as_str()));
        }
    }
}

async fn services_with_bad_endpoints_or_shared_names_are_refused() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let mut settings = gateway.snapshot().unwrap().settings;
    let label = nonce();
    settings.search_services = vec![
        SearchConfig::new(label.clone(), SearchApi::Brave, nonce()),
        SearchConfig::new(label.to_uppercase(), SearchApi::Exa, nonce()),
    ];
    let reply = request(&gateway, Command::SaveSettings(Box::new(settings.clone()))).await;
    let Reply::Error(report) = reply else {
        panic!("refused: {reply:?}");
    };
    assert_eq!(report.kind, ErrorKind::InvalidRequest);
    settings.search_services = vec![SearchConfig {
        base_url: format!("http://{}.example", nonce()),
        ..SearchConfig::new(label, SearchApi::Exa, nonce())
    }];
    let reply = request(&gateway, Command::SaveSettings(Box::new(settings))).await;
    assert!(
        matches!(reply, Reply::Error(ref r) if r.kind == ErrorKind::InvalidRequest),
        "{reply:?}"
    );
    assert!(
        gateway
            .snapshot()
            .unwrap()
            .settings
            .search_services
            .is_empty()
    );
}
