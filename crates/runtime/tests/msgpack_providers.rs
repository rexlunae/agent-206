//! MessagePack negotiation with an OpenAI-compatible server that offers it
//! (Joshua's behaviour), and the JSON fallback when it does not (RUN-100..105).
use a206_core::*;
use a206_runtime::{backends::Progress, msgpack, provider, retry::RetryPolicy};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

/// One request the server received: whether its body was MessagePack, the
/// decoded body, and whether it was answered in MessagePack.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    msgpack_body: bool,
    body: Value,
    msgpack_reply: bool,
}

#[derive(Clone)]
struct Server {
    /// The server reads and writes MessagePack; when false it behaves like
    /// an older server that knows only JSON.
    speaks: Arc<AtomicBool>,
    model: String,
    text: Vec<String>,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// The bearer token the broker must attach, for a brokered server.
    key: Option<String>,
    /// Answer every completion with a JSON rate limit.
    limited: Arc<AtomicBool>,
    /// Answer every completion with this MessagePack error, as a server
    /// that speaks it does.
    error: Arc<Mutex<Option<Value>>>,
}

async fn handle(
    State(server): State<Server>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let speaks = server.speaks.load(Ordering::SeqCst);
    let msgpack_body = msgpack::is_msgpack(&header("content-type"));
    if let Some(key) = &server.key {
        assert_eq!(header("authorization"), format!("Bearer {key}"));
    }
    if server.limited.load(Ordering::SeqCst) && uri.path().ends_with("/completions") {
        server.seen.lock().unwrap().push(Seen {
            path: uri.path().to_owned(),
            msgpack_body,
            body: Value::Null,
            msgpack_reply: false,
        });
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [("content-type", "application/json"), ("retry-after", "10")],
            r#"{"error": {"type": "rate_limit"}}"#,
        )
            .into_response();
    }
    let error = server.error.lock().unwrap().clone();
    if let Some(error) = error.filter(|_| uri.path().ends_with("/completions")) {
        server.seen.lock().unwrap().push(Seen {
            path: uri.path().to_owned(),
            msgpack_body,
            body: Value::Null,
            msgpack_reply: true,
        });
        return (
            StatusCode::BAD_REQUEST,
            [("content-type", "application/msgpack")],
            msgpack::encode(&error).unwrap(),
        )
            .into_response();
    }
    if msgpack_body && !speaks {
        // What a JSON-only extractor answers.
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            [("content-type", "text/plain")],
            "Expected request with `Content-Type: application/json`",
        )
            .into_response();
    }
    let body = if body.is_empty() {
        Value::Null
    } else if msgpack_body {
        msgpack::decode(&body).unwrap()
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    let reply_msgpack = speaks && header("accept").starts_with("application/msgpack");
    server.seen.lock().unwrap().push(Seen {
        path: uri.path().to_owned(),
        msgpack_body,
        body: body.clone(),
        msgpack_reply: reply_msgpack,
    });
    if uri.path().ends_with("/models") {
        let catalog =
            json!({"object": "list", "data": [{"id": server.model, "context_length": 4096}]});
        return if reply_msgpack {
            (
                [("content-type", "application/msgpack")],
                msgpack::encode(&catalog).unwrap(),
            )
                .into_response()
        } else {
            axum::Json(catalog).into_response()
        };
    }
    let mut events: Vec<Value> = server
        .text
        .iter()
        .map(|piece| json!({"choices": [{"index": 0, "delta": {"content": piece}}]}))
        .collect();
    events.push(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}));
    events.push(json!({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 2}}));
    if reply_msgpack {
        let mut bytes: Vec<u8> = events
            .iter()
            .flat_map(|event| msgpack::encode(event).unwrap())
            .collect();
        bytes.extend(msgpack::encode(&json!("[DONE]")).unwrap());
        // Pieces split mid-value, as a network read may.
        let pieces: Vec<Result<Vec<u8>, std::io::Error>> =
            bytes.chunks(5).map(|c| Ok(c.to_vec())).collect();
        (
            [("content-type", "application/msgpack")],
            axum::body::Body::from_stream(futures_util::stream::iter(pieces)),
        )
            .into_response()
    } else {
        let mut sse: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
        sse.push_str("data: [DONE]\n\n");
        ([("content-type", "text/event-stream")], sse).into_response()
    }
}

async fn start(speaks: bool) -> (Server, ProviderConfig) {
    start_keyed(speaks, None).await
}

async fn start_keyed(speaks: bool, key: Option<String>) -> (Server, ProviderConfig) {
    let server = Server {
        speaks: Arc::new(AtomicBool::new(speaks)),
        model: Id::new_v4().to_string(),
        text: vec![Id::new_v4().to_string(), Id::new_v4().to_string()],
        seen: Arc::default(),
        key,
        limited: Arc::default(),
        error: Arc::default(),
    };
    let router = Router::new().fallback(handle).with_state(server.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    // Detached: the server lives as long as the test's runtime.
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let config = ProviderConfig {
        id: Id::new_v4(),
        label: Id::new_v4().to_string(),
        base_url: format!("http://{address}/v1"),
        credential: None,
        api: ProviderApi::OpenAi,
        shared: false,
    };
    (server, config)
}

fn info(server: &Server, config: &ProviderConfig) -> ModelInfo {
    ModelInfo {
        key: ModelKey {
            provider: config.id,
            model: server.model.clone(),
        },
        name: server.model.clone(),
        context_limit: None,
        output_limit: None,
        input_cost_per_token: None,
        output_cost_per_token: None,
        reasoning: None,
        reasoning_efforts: vec![],
        reasoning_object: false,
        image_input: None,
    }
}

fn conversation(info: &ModelInfo) -> Thread {
    let mut thread = Thread::new(Id::new_v4().to_string(), Mode::Chat);
    thread.model = Some(info.key.clone());
    thread.messages.push(Message {
        id: Id::new_v4(),
        role: Role::User,
        text: Id::new_v4().to_string(),
        attachments: vec![],
        images: vec![],
        at: provider::now(),
        backend: CodingBackend::Native,
        tool_calls: vec![],
        compaction: None,
        reasoning: String::new(),
        reasoning_shortened: false,
        timing: None,
    });
    thread
}

/// Run one completion and return its text, the deltas streamed, and usage.
async fn complete(server: &Server, config: &ProviderConfig) -> (String, String, Usage) {
    complete_with(server, config, std::path::Path::new("/nonexistent"), None).await
}

async fn complete_with(
    server: &Server,
    config: &ProviderConfig,
    root: &std::path::Path,
    pairing: Option<&BrokerPairing>,
) -> (String, String, Usage) {
    try_complete(server, config, root, pairing).await.unwrap()
}

async fn try_complete(
    server: &Server,
    config: &ProviderConfig,
    root: &std::path::Path,
    pairing: Option<&BrokerPairing>,
) -> Result<(String, String, Usage), provider::ProviderError> {
    let info = info(server, config);
    let thread = conversation(&info);
    let (progress, mut deltas) = tokio::sync::mpsc::channel(64);
    let turn = provider::complete(
        config,
        provider::Broker { root, pairing },
        provider::Ask {
            thread: &thread,
            prompt: "system",
            info: &info,
            tools: &[],
            images: &provider::ImageData::default(),
        },
        &progress,
        &RetryPolicy::NONE,
    )
    .await?;
    let mut streamed = String::new();
    while let Ok(update) = deltas.try_recv() {
        if let Progress::Delta(delta) = update {
            streamed.push_str(&delta);
        }
    }
    Ok((turn.text, streamed, turn.usage))
}

fn take(server: &Server) -> Vec<Seen> {
    std::mem::take(&mut *server.seen.lock().unwrap())
}

#[tokio::test]
async fn a_server_that_offers_messagepack_gets_it_both_ways() {
    let (server, config) = start(true).await;
    let expected = server.text.concat();

    // First contact: the body is JSON, the reply is MessagePack frames.
    let (text, streamed, usage) = complete(&server, &config).await;
    assert_eq!(text, expected);
    assert_eq!(streamed, expected);
    assert_eq!(usage.input_tokens, Some(3));
    assert_eq!(usage.output_tokens, Some(2));
    let first = take(&server);
    assert_eq!(first.len(), 1);
    assert!(!first[0].msgpack_body);
    assert!(first[0].msgpack_reply);

    // Learned: the next body is MessagePack, carrying the same request.
    let (text, _, _) = complete(&server, &config).await;
    assert_eq!(text, expected);
    let second = take(&server);
    assert!(second[0].msgpack_body);
    assert!(second[0].msgpack_reply);
    assert_eq!(second[0].body["model"], first[0].body["model"]);
    assert_eq!(second[0].body["stream"], json!(true));
    assert_eq!(
        second[0].body["messages"].as_array().unwrap().len(),
        first[0].body["messages"].as_array().unwrap().len()
    );

    // The server is replaced by one that knows only JSON: the refused
    // MessagePack body is sent again as JSON, and JSON stays.
    server.speaks.store(false, Ordering::SeqCst);
    let (text, streamed, _) = complete(&server, &config).await;
    assert_eq!(text, expected);
    assert_eq!(streamed, expected);
    let fallback = take(&server);
    assert_eq!(
        fallback.len(),
        1,
        "the refused attempt never reached a route"
    );
    assert!(!fallback[0].msgpack_body);
    assert!(!fallback[0].msgpack_reply);
    complete(&server, &config).await;
    assert!(!take(&server)[0].msgpack_body);
}

#[tokio::test]
async fn a_messagepack_catalog_is_read_and_teaches_the_endpoint() {
    let (server, config) = start(true).await;
    let broker = provider::Broker {
        root: std::path::Path::new("/nonexistent"),
        pairing: None,
    };
    let catalog = provider::catalog(&config, broker).await.unwrap();
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.models[0].key.model, server.model);
    assert_eq!(catalog.models[0].context_limit, Some(4096));
    assert!(take(&server)[0].msgpack_reply);
    // The very first completion already sends MessagePack.
    let (text, _, _) = complete(&server, &config).await;
    assert_eq!(text, server.text.concat());
    let seen = take(&server);
    assert!(seen[0].path.ends_with("/chat/completions"));
    assert!(seen[0].msgpack_body);
}

#[tokio::test]
async fn a_json_only_server_is_spoken_to_in_json() {
    let (server, config) = start(false).await;
    for _ in 0..2 {
        let (text, streamed, _) = complete(&server, &config).await;
        assert_eq!(text, server.text.concat());
        assert_eq!(streamed, text);
        let seen = take(&server);
        assert_eq!(seen.len(), 1);
        assert!(!seen[0].msgpack_body);
        assert!(!seen[0].msgpack_reply);
    }
}

/// An unlocked vault holding `key` for `origin`, and a gateway pairing.
#[cfg(unix)]
async fn start_broker(origin: &str, key: &str) -> (tempfile::TempDir, String, BrokerPairing) {
    use a206_broker::*;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let serving = root.clone();
    // Detached: the broker lives as long as the test's runtime.
    tokio::spawn(async move { serve(&serving).await.unwrap() });
    while !socket_path(&root).exists() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let mut user = Client::connect(&root, Role::User).await.unwrap();
    user.call(Request::Unlock {
        password: WireSecret::new(Id::new_v4().to_string()),
        totp: None,
        create: true,
    })
    .await
    .unwrap();
    let name = Id::new_v4().to_string();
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
        value: WireValue::Single(WireSecret::new(key.to_owned())),
        replace: false,
    })
    .await
    .unwrap();
    let Reply::GatewayPairing { token } = user.call(Request::PairGateway).await.unwrap() else {
        panic!("expected a pairing");
    };
    (dir, name, BrokerPairing::new(token.expose().to_owned()))
}

#[cfg(unix)]
#[tokio::test]
async fn a_token_protected_local_server_negotiates_through_the_broker() {
    let key = Id::new_v4().to_string();
    let (server, mut config) = start_keyed(true, Some(key.clone())).await;
    let origin = config.base_url.trim_end_matches("/v1").to_owned();
    let (dir, credential, pairing) = start_broker(&origin, &key).await;
    config.credential = Some(credential);
    // The gateway holds the pairing's anchor for as long as it uses it.
    let _anchor = provider::verify_pairing(dir.path(), &pairing)
        .await
        .unwrap();
    let expected = server.text.concat();

    let broker = provider::Broker {
        root: dir.path(),
        pairing: Some(&pairing),
    };
    let catalog = provider::catalog(&config, broker).await.unwrap();
    assert_eq!(catalog.models[0].key.model, server.model);
    assert!(take(&server)[0].msgpack_reply);

    let (text, streamed, usage) = complete_with(&server, &config, dir.path(), Some(&pairing)).await;
    assert_eq!(text, expected);
    assert_eq!(streamed, expected);
    assert_eq!(usage.output_tokens, Some(2));
    let seen = take(&server);
    assert!(seen[0].msgpack_body, "learned from the catalog");
    assert!(seen[0].msgpack_reply);

    server.speaks.store(false, Ordering::SeqCst);
    let (text, _, _) = complete_with(&server, &config, dir.path(), Some(&pairing)).await;
    assert_eq!(text, expected);
    let seen = take(&server);
    assert_eq!(seen.len(), 1);
    assert!(!seen[0].msgpack_body);
    assert!(!seen[0].msgpack_reply);
}

#[tokio::test]
async fn a_rate_limit_is_never_taken_for_a_format_refusal() {
    let (server, config) = start(true).await;
    complete(&server, &config).await;
    take(&server);
    server.limited.store(true, Ordering::SeqCst);
    let error = try_complete(&server, &config, std::path::Path::new("/nonexistent"), None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            provider::ProviderError::Status {
                status: 429,
                retry_after: Some(wait),
                ..
            } if wait.as_secs() == 10
        ),
        "{error:?}"
    );
    let seen = take(&server);
    assert_eq!(seen.len(), 1, "no immediate resend");
    assert!(seen[0].msgpack_body);
}

#[tokio::test]
async fn a_messagepack_error_keeps_its_code_and_nothing_else() {
    let (server, config) = start(true).await;
    complete(&server, &config).await;
    take(&server);
    let code = "context_length_exceeded";
    let echoed = Id::new_v4().to_string();
    for (status_code, kind) in [(Some(code), "invalid_request_error"), (None, code)] {
        let mut error = json!({"type": kind, "message": echoed});
        if let Some(code) = status_code {
            error["code"] = json!(code);
        }
        *server.error.lock().unwrap() = Some(json!({"error": error}));
        let failure = try_complete(&server, &config, std::path::Path::new("/nonexistent"), None)
            .await
            .unwrap_err();
        let provider::ProviderError::Status {
            status: 400,
            code: Some(got),
            ..
        } = &failure
        else {
            panic!("{failure:?}");
        };
        assert_eq!(got, status_code.unwrap_or(code));
        assert!(!format!("{failure} {failure:?}").contains(&echoed));
        let seen = take(&server);
        assert_eq!(seen.len(), 1, "a MessagePack refusal is not resent as JSON");
        assert!(seen[0].msgpack_body);
    }
}
