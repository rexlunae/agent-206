use super::*;
use serde_json::{Value, json};
use std::sync::Mutex;

/// Why the fake carrier failed an exchange.
#[derive(Debug, thiserror::Error)]
#[error("the fake carrier refused the exchange")]
struct Refused;

/// A server speaking MCP over the carrier in memory: it records every
/// exchange and answers like a Streamable HTTP server with sessions.
struct FakeServer {
    session: String,
    tool: String,
    seen: Mutex<Vec<Exchange>>,
    /// Answer posts as event streams (else as JSON).
    streams: bool,
    /// End the initialization stream after a resume cursor, and send the
    /// result only to the client that resumes from it.
    interrupts: bool,
    /// The initialization result, held for the resume.
    held: Mutex<Option<Value>>,
}

/// The cursor an interrupted initialization stream leaves.
const CURSOR: &str = "init-7";

impl FakeServer {
    fn new(streams: bool) -> Arc<Self> {
        Arc::new(Self {
            session: uuid::Uuid::new_v4().to_string(),
            tool: uuid::Uuid::new_v4().simple().to_string(),
            seen: Mutex::default(),
            streams,
            interrupts: false,
            held: Mutex::default(),
        })
    }
    fn interrupting() -> Arc<Self> {
        let mut server = Arc::into_inner(Self::new(true)).unwrap();
        server.interrupts = true;
        Arc::new(server)
    }
    fn seen(&self) -> Vec<Exchange> {
        self.seen.lock().unwrap().clone()
    }
    fn answer(&self, exchange: &Exchange) -> (u16, Option<Value>, Option<String>) {
        if exchange.method == Method::Delete {
            return (200, None, None);
        }
        if exchange.method == Method::Get {
            return (405, None, None);
        }
        let message: Value = serde_json::from_slice(exchange.body.as_deref().unwrap()).unwrap();
        let Some(id) = message.get("id").cloned() else {
            return (202, None, None);
        };
        let method = message["method"].as_str().unwrap();
        if method != "initialize" && exchange.session.as_deref() != Some(&self.session) {
            return (404, None, None);
        }
        let result = match method {
            "initialize" => json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "1"},
            }),
            "tools/list" => json!({"tools": [
                {"name": self.tool, "inputSchema": {"type": "object"}}
            ]}),
            "tools/call" => json!({"content": [
                {"type": "text", "text": message["params"]["arguments"]["say"]}
            ]}),
            _ => return (400, None, None),
        };
        let session = (method == "initialize").then(|| self.session.clone());
        (
            200,
            Some(json!({"jsonrpc": "2.0", "id": id, "result": result})),
            session,
        )
    }
}

impl Carrier for FakeServer {
    type Error = Refused;
    fn send(&self, exchange: Exchange) -> BoxFuture<'static, Result<Answer<Refused>, Refused>> {
        self.seen.lock().unwrap().push(exchange.clone());
        let resumed = exchange.method == Method::Get
            && exchange
                .headers
                .iter()
                .any(|(name, value)| name == "last-event-id" && value == CURSOR);
        let (status, message, session) = match self.held.lock().unwrap().take() {
            Some(message) if resumed => (200, Some(message), None),
            _ => self.answer(&exchange),
        };
        let initialize = exchange.body.as_deref().is_some_and(|body| {
            serde_json::from_slice::<Value>(body).unwrap()["method"] == "initialize"
        });
        let (content_type, body) = match message {
            Some(message) if self.interrupts && initialize => {
                *self.held.lock().unwrap() = Some(message);
                (
                    Some(EVENT_STREAM.to_owned()),
                    format!("id: {CURSOR}\nretry: 1\ndata:\n\n").into_bytes(),
                )
            }
            None => (None, vec![]),
            Some(message) if self.streams => (
                Some(EVENT_STREAM.to_owned()),
                format!("id: 7\ndata: {message}\n\n").into_bytes(),
            ),
            Some(message) => (Some(JSON.to_owned()), message.to_string().into_bytes()),
        };
        // Split, so the client must join what arrives in pieces.
        let pieces: Vec<Result<Bytes, Refused>> = body
            .chunks(5)
            .map(|piece| Ok(Bytes::copy_from_slice(piece)))
            .collect();
        Box::pin(async move {
            Ok(Answer {
                status,
                content_type,
                session,
                body: futures_util::stream::iter(pieces).boxed(),
            })
        })
    }
}

fn url() -> String {
    format!("https://{}.example/mcp", uuid::Uuid::new_v4().simple())
}

async fn sessions_list_and_call_tools_through_the_carrier(streams: bool) {
    let server = FakeServer::new(streams);
    let url = url();
    let session = connect(server.clone(), &url, crate::Limits::default())
        .await
        .unwrap();
    assert_eq!(session.server(), Some("fake 1"));
    assert_eq!(
        session.tools().iter().map(|t| &t.name).collect::<Vec<_>>(),
        [&server.tool]
    );
    let said = uuid::Uuid::new_v4().to_string();
    let mut arguments = serde_json::Map::new();
    arguments.insert("say".into(), Value::String(said.clone()));
    let output = session.call(&server.tool, arguments, None).await.unwrap();
    assert_eq!(output.content, [crate::Content::Text(said)]);
    session.stop();
    session.closed().await;

    let seen = server.seen();
    assert!(seen.iter().all(|exchange| exchange.url == url));
    // Initialization carries no session; everything after it carries the
    // one the server assigned, and the protocol version once agreed.
    let (first, rest) = seen.split_first().unwrap();
    assert_eq!(
        (first.method, first.session.as_deref()),
        (Method::Post, None)
    );
    assert!(!rest.is_empty());
    for exchange in rest {
        assert_eq!(exchange.session.as_deref(), Some(server.session.as_str()));
        if exchange.method == Method::Post {
            assert!(
                exchange
                    .headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("mcp-protocol-version")),
                "a post after initialization lacks the protocol version"
            );
        }
    }
    // Stopping ends the session at the server.
    assert_eq!(seen.last().unwrap().method, Method::Delete);
    // The standing event stream is never opened through the carrier.
    assert!(!seen.iter().any(|exchange| exchange.method == Method::Get));
}

#[tokio::test]
async fn sessions_work_over_event_stream_answers() {
    sessions_list_and_call_tools_through_the_carrier(true).await;
}

#[tokio::test]
async fn sessions_work_over_json_answers() {
    sessions_list_and_call_tools_through_the_carrier(false).await;
}

#[tokio::test]
async fn an_initialization_the_server_interrupts_is_resumed_from_its_cursor() {
    let server = FakeServer::interrupting();
    let session = connect(server.clone(), &url(), crate::Limits::default())
        .await
        .unwrap();
    assert_eq!(session.server(), Some("fake 1"));
    let seen = server.seen();
    assert_eq!(seen[1].method, Method::Get, "{seen:?}");
    assert_eq!(seen[1].session.as_deref(), Some(server.session.as_str()));
    session.stop();
}

#[tokio::test]
async fn a_start_that_times_out_ends_its_open_exchanges() {
    /// Never answers; each open exchange holds a count on `open`.
    struct Silent {
        open: Arc<()>,
    }
    impl Carrier for Silent {
        type Error = Refused;
        fn send(&self, _: Exchange) -> BoxFuture<'static, Result<Answer<Refused>, Refused>> {
            let open = self.open.clone();
            Box::pin(async move {
                let _open = open;
                std::future::pending().await
            })
        }
    }
    let open = Arc::new(());
    let limits = crate::Limits {
        connect_timeout: Duration::from_millis(50),
        ..crate::Limits::default()
    };
    let failed = connect(Arc::new(Silent { open: open.clone() }), &url(), limits).await;
    assert!(matches!(failed, Err(crate::McpError::Timeout(_))));
    // The carrier is still held by the transport's worker; its exchange is not.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while Arc::strong_count(&open) > 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "an exchange outlived the failed start"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_refused_credential_fails_the_start_with_its_status() {
    struct Unauthorized;
    impl Carrier for Unauthorized {
        type Error = Refused;
        fn send(&self, _: Exchange) -> BoxFuture<'static, Result<Answer<Refused>, Refused>> {
            Box::pin(async {
                Ok(Answer {
                    status: 401,
                    content_type: None,
                    session: None,
                    body: futures_util::stream::empty().boxed(),
                })
            })
        }
    }
    let failed = connect(Arc::new(Unauthorized), &url(), crate::Limits::default()).await;
    let Err(error) = failed else {
        panic!("a server that refused the credential started a session");
    };
    let mut chain = String::new();
    let mut source: Option<&dyn std::error::Error> = Some(&error);
    while let Some(error) = source {
        chain.push_str(&error.to_string());
        source = error.source();
    }
    assert!(chain.contains("401"), "{chain}");
}

#[tokio::test]
async fn a_carrier_failure_reaches_the_caller_typed() {
    struct Broken;
    impl Carrier for Broken {
        type Error = Refused;
        fn send(&self, _: Exchange) -> BoxFuture<'static, Result<Answer<Refused>, Refused>> {
            Box::pin(async { Err(Refused) })
        }
    }
    let client = HttpClient::new(Arc::new(Broken), CancellationToken::new());
    let message: ClientJsonRpcMessage =
        serde_json::from_value(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .unwrap();
    let failed = client
        .post_message(url().into(), message, None, None, HashMap::new())
        .await;
    assert!(matches!(failed, Err(StreamableHttpError::Client(Refused))));
}
