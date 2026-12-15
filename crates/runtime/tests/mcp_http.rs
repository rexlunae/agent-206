//! A remote MCP server reached over Streamable HTTP through the vault broker
//! (INT-031): the broker attaches the server's bearer token for its origin,
//! the gateway never holds it, and a thread calls the server's tools only
//! with the network grant. Every identifier, token and value is generated
//! at runtime.
#![cfg(unix)]
mod support;

use a206_core::{agents::*, *};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, Method, StatusCode},
    response::IntoResponse,
    routing::any,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use support::*;

type Gateway = a206_runtime::gateway::Gateway;

/// Each exchange the server answered: its method and session.
type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// A Streamable HTTP MCP server that answers only its own token and
/// records each exchange's method and session.
#[derive(Clone)]
struct Remote {
    token: String,
    session: String,
    tool: String,
    seen: Seen,
}

async fn answer(
    State(remote): State<Remote>,
    method: Method,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    if header("authorization") != Some(format!("Bearer {}", remote.token)) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let session = header("mcp-session-id");
    remote
        .seen
        .lock()
        .unwrap()
        .push((method.to_string(), session.clone()));
    if method != Method::POST {
        return StatusCode::OK.into_response();
    }
    let message: Value = serde_json::from_slice(&body).unwrap();
    let Some(id) = message.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let name = message["method"].as_str().unwrap();
    if name != "initialize" && session.as_deref() != Some(&remote.session) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let result = match name {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "remote", "version": "1"},
        }),
        "tools/list" => json!({"tools": [
            {"name": remote.tool, "inputSchema": {"type": "object"}}
        ]}),
        "tools/call" => json!({"content": [
            {"type": "text", "text": message["params"]["arguments"]["say"]}
        ]}),
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let reply = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
    (
        [
            ("content-type", "application/json".to_owned()),
            ("mcp-session-id", remote.session.clone()),
        ],
        reply,
    )
        .into_response()
}

async fn serve(remote: Remote) -> String {
    let router = Router::new().route("/mcp", any(answer)).with_state(remote);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    // Detached: the server lives as long as the test's runtime.
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    origin
}

/// An unlocked broker in a new profile holding `token` bound to `origin`;
/// the credential's name and a gateway pairing.
async fn broker(
    origin: &str,
    token: &str,
) -> (
    tempfile::TempDir,
    String,
    BrokerPairing,
    a206_broker::Client,
) {
    use a206_broker::*;
    let dir = tempfile::tempdir().unwrap();
    let serving = dir.path().to_owned();
    // Detached: the broker lives as long as the test's runtime.
    tokio::spawn(async move { serve(&serving).await.unwrap() });
    let mut user = loop {
        match Client::connect(dir.path(), Role::User).await {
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
        value: WireValue::Single(WireSecret::new(token.to_owned())),
        replace: false,
    })
    .await
    .unwrap();
    let Reply::GatewayPairing { token } = user.call(Request::PairGateway).await.unwrap() else {
        panic!("expected a pairing");
    };
    (
        dir,
        name,
        BrokerPairing::new(token.expose().to_owned()),
        user,
    )
}

fn remote_entry(url: String, credential: Option<String>) -> McpServerConfig {
    McpServerConfig {
        name: format!("r{}", &nonce()[..8]),
        enabled: true,
        executable: String::new(),
        runtime_root: String::new(),
        http: Some(McpHttp { url, credential }),
        args: vec![],
        env: Default::default(),
        capabilities: [Capability::Network].into(),
        project: None,
        default_policy: ToolPolicy::Ask,
        tools: Default::default(),
        timeout_seconds: None,
        program_directories: false,
    }
}

fn status(gateway: &Gateway, name: &str) -> McpServerStatus {
    gateway
        .snapshot()
        .unwrap()
        .mcp_servers
        .into_iter()
        .find(|status| status.name == name)
        .unwrap()
}

#[tokio::test]
async fn a_remote_server_is_reached_through_the_broker_with_its_token() {
    let remote = Remote {
        token: nonce(),
        session: nonce(),
        tool: nonce().replace('-', "_"),
        seen: Arc::default(),
    };
    let origin = serve(remote.clone()).await;
    let (state, credential, pairing, _user) = broker(&origin, &remote.token).await;
    let gateway = Gateway::open(state.path()).unwrap();
    assert_eq!(
        request(&gateway, Command::PairBroker { pairing }).await,
        Reply::Ok
    );
    let url = format!("{origin}/mcp");
    let entry = remote_entry(url.clone(), Some(credential));
    // Without a credential the server refuses, and the start fails.
    let anonymous = remote_entry(url, None);
    let mut settings = gateway.snapshot().unwrap().settings;
    settings.mcp_servers = vec![entry.clone(), anonymous.clone()];
    assert_eq!(
        request(&gateway, Command::SaveSettings(Box::new(settings))).await,
        Reply::Ok
    );

    let refused = request(
        &gateway,
        Command::ConnectMcpServer {
            name: anonymous.name.clone(),
        },
    )
    .await;
    assert!(matches!(refused, Reply::Error(_)), "{refused:?}");
    assert_eq!(
        status(&gateway, &anonymous.name).state,
        McpServerState::Failed
    );
    assert!(remote.seen.lock().unwrap().is_empty());

    assert_eq!(
        request(
            &gateway,
            Command::ConnectMcpServer {
                name: entry.name.clone(),
            },
        )
        .await,
        Reply::Ok
    );
    let connected = status(&gateway, &entry.name);
    assert_eq!(connected.state, McpServerState::Connected);
    assert_eq!(connected.server.as_deref(), Some("remote 1"));
    assert_eq!(
        connected.tools.iter().map(|t| &t.name).collect::<Vec<_>>(),
        [&remote.tool]
    );

    // A thread with the network grant calls the tool, once approved.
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
    let said = nonce();
    let mut arguments = serde_json::Map::new();
    arguments.insert("say".into(), Value::String(said.clone()));
    let output = gateway
        .call_mcp_tool(
            thread.id,
            &entry.name,
            &remote.tool,
            arguments.clone(),
            a206_mcp::Approval::Approved,
        )
        .await
        .unwrap();
    assert_eq!(output.content, [a206_mcp::Content::Text(said)]);

    // Without the network grant the server is not callable.
    assert_eq!(
        request(
            &gateway,
            Command::SetBackend {
                thread: thread.id,
                backend: CodingBackend::Native,
                capabilities: Default::default(),
            },
        )
        .await,
        Reply::Ok
    );
    let denied = gateway
        .call_mcp_tool(
            thread.id,
            &entry.name,
            &remote.tool,
            arguments,
            a206_mcp::Approval::Approved,
        )
        .await;
    assert!(denied.is_err());

    // Disconnecting ends the session at the server.
    assert_eq!(
        request(
            &gateway,
            Command::DisconnectMcpServer {
                name: entry.name.clone(),
            },
        )
        .await,
        Reply::Ok
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let seen = remote.seen.lock().unwrap().clone();
        if seen.last().is_some_and(|(method, _)| method == "DELETE") {
            // Every exchange after initialization named the session.
            assert!(
                seen[1..]
                    .iter()
                    .all(|(_, session)| session.as_deref() == Some(remote.session.as_str()))
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the session was not ended: {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_agent_calls_a_remote_server_only_with_the_vaults_leave_to_use_its_credential() {
    use a206_broker::{Reply as BrokerReply, Request as BrokerRequest};
    use a206_vault::{AgentEntry, AgentLevel, AgentList};
    let remote = Remote {
        token: nonce(),
        session: nonce(),
        tool: nonce().replace('-', "_"),
        seen: Arc::default(),
    };
    let origin = serve(remote.clone()).await;
    let (state, credential, pairing, mut user) = broker(&origin, &remote.token).await;
    let gateway = Gateway::open(state.path()).unwrap();
    assert_eq!(
        request(&gateway, Command::PairBroker { pairing }).await,
        Reply::Ok
    );
    let entry = remote_entry(format!("{origin}/mcp"), Some(credential.clone()));
    let workspace = tempfile::tempdir().unwrap();
    let Reply::Project(project) = request(
        &gateway,
        Command::CreateProject {
            name: nonce(),
            root: workspace.path().to_path_buf(),
            create: false,
        },
    )
    .await
    else {
        panic!("project created");
    };
    let mut settings = gateway.snapshot().unwrap().settings;
    settings.mcp_servers = vec![entry.clone()];
    assert_eq!(
        request(&gateway, Command::SaveSettings(Box::new(settings))).await,
        Reply::Ok
    );
    let agent = format!("a{}", &nonce()[..12]);
    let saved = request(
        &gateway,
        Command::SaveAgent {
            draft: AgentDraft {
                id: agent.clone(),
                name: nonce(),
                role: nonce(),
                personality: None,
                function: Function::Research,
                instructions: String::new(),
                model: None,
                helper_models: vec![],
                capabilities: None,
                // The network acts beyond the project: granted on the agent.
                everywhere: [Capability::Network].into(),
                tool_permissions: Default::default(),
                routes: vec![],
                reviewers: vec![],
                skills: vec![],
                max_active: 1,
                effort: None,
                accepts_from: vec![],
                avatar: None,
                disabled: false,
            },
            expected_digest: None,
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    let staffed = request(
        &gateway,
        Command::SetStaffing {
            staffing: Staffing {
                agent: agent.clone(),
                project: project.id,
                capabilities: Default::default(),
                tool_permissions: Default::default(),
                budget: ToolBudget::default(),
                daily_tokens: None,
                default: false,
            },
            expected: None,
        },
    )
    .await;
    assert_eq!(staffed, Reply::Ok);
    let Reply::Thread(conversation) = request(
        &gateway,
        Command::StartAgentConversation {
            project: project.id,
            agent: agent.clone(),
            title: nonce(),
        },
    )
    .await
    else {
        panic!("agent conversation refused");
    };
    assert_eq!(
        request(
            &gateway,
            Command::ConnectMcpServer {
                name: entry.name.clone(),
            },
        )
        .await,
        Reply::Ok
    );
    let said = nonce();
    let mut arguments = serde_json::Map::new();
    arguments.insert("say".into(), Value::String(said.clone()));
    let call = || {
        gateway.call_mcp_tool(
            conversation.id,
            &entry.name,
            &remote.tool,
            arguments.clone(),
            a206_mcp::Approval::Approved,
        )
    };
    let calls = || {
        remote
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "POST")
            .count()
    };

    // The server's session spends the credential, but an agent's call is
    // the agent's use of it: refused while agents may not use it.
    let before = calls();
    let refused = call().await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(calls(), before, "a refused call reached the server");

    user.call(BrokerRequest::SetAgentAccess { enabled: true })
        .await
        .unwrap();
    let BrokerReply::AgentList { incarnation, .. } = user
        .call(BrokerRequest::AgentList {
            name: credential.clone(),
        })
        .await
        .unwrap()
    else {
        panic!("no access list");
    };
    user.call(BrokerRequest::SetAgentList {
        name: credential,
        incarnation,
        expected: AgentList::new(),
        agents: AgentList::from([(
            agent,
            AgentEntry {
                level: AgentLevel::Use,
                disabled: None,
            },
        )]),
    })
    .await
    .unwrap();
    let output = call().await.unwrap();
    assert_eq!(output.content, [a206_mcp::Content::Text(said)]);
}
