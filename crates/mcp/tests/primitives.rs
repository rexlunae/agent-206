//! Deterministic in-memory mock-server tests for MCP client primitives
//! (`INT-033`): resources, resource templates, prompts, list-change
//! notifications, and server-initiated sampling & elicitation hooks.
use a206_core::Ignore;
use a206_mcp::{
    Content, ElicitationAction, ElicitationHandler, ElicitationRequest, ElicitationResponse,
    Limits, McpAppResource, McpAppSandboxBoundary, McpError, MessageRole, ResourceContent,
    SamplingHandler, SamplingRequest, SamplingResponse, ServerNotificationEvent, Session,
    SessionHooks,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

struct MockServerControl {
    trigger_list_changed: tokio::sync::mpsc::UnboundedSender<Value>,
    server_replies: tokio::sync::mpsc::UnboundedReceiver<Value>,
    tools_expanded: Arc<AtomicBool>,
}

async fn start_mock_primitives_server(hooks: SessionHooks) -> (Session, MockServerControl) {
    let (client, server) = tokio::io::duplex(1 << 16);
    let (push_tx, mut push_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let (reply_tx, reply_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let tools_expanded = Arc::new(AtomicBool::new(false));
    let expanded_srv = tools_expanded.clone();

    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = tokio::io::BufReader::new(read).lines();
        loop {
            tokio::select! {
                pushed = push_rx.recv() => {
                    let Some(msg) = pushed else { break };
                    if write.write_all(format!("{msg}\n").as_bytes()).await.is_err() {
                        break;
                    }
                }
                line = lines.next_line() => {
                    let Ok(Some(line)) = line else { break };
                    let message: Value = serde_json::from_str(&line).unwrap();
                    // Client replies to server-initiated requests (sampling / elicitation)
                    // have no `method` field.
                    if message.get("method").is_none() {
                        reply_tx.send(message).ignore();
                        continue;
                    }
                    let Some(id) = message.get("id").cloned() else {
                        continue;
                    };
                    let result = match message["method"].as_str() {
                        Some("initialize") => json!({
                            "protocolVersion": message["params"]["protocolVersion"],
                            "capabilities": {
                                "tools": { "listChanged": true },
                                "resources": { "listChanged": true },
                                "prompts": { "listChanged": true }
                            },
                            "serverInfo": { "name": "primitives-mock", "version": "1.0" }
                        }),
                        Some("tools/list") => {
                            if expanded_srv.load(Ordering::SeqCst) {
                                json!({
                                    "tools": [
                                        { "name": "ping", "inputSchema": { "type": "object" } },
                                        { "name": "extra", "inputSchema": { "type": "object" } }
                                    ]
                                })
                            } else {
                                json!({
                                    "tools": [
                                        { "name": "ping", "inputSchema": { "type": "object" } }
                                    ]
                                })
                            }
                        }
                        Some("tools/call") => {
                            // Hold the call in flight so SEP-2260 server-to-client
                            // sampling/elicitation requests are associated with an active call.
                            continue;
                        }
                        Some("resources/list") => json!({
                            "resources": [
                                {
                                    "uri": "doc://guide/readme",
                                    "name": "readme",
                                    "title": "Guide",
                                    "description": "Project guide",
                                    "mimeType": "text/markdown",
                                    "size": 12
                                },
                                {
                                    "uri": "ui://dashboard/main",
                                    "name": "dashboard",
                                    "mimeType": "text/html;profile=mcp-app"
                                }
                            ]
                        }),
                        Some("resources/templates/list") => json!({
                            "resourceTemplates": [
                                {
                                    "uriTemplate": "doc://guide/{section}",
                                    "name": "guide-section",
                                    "mimeType": "text/markdown"
                                }
                            ]
                        }),
                        Some("resources/read") => {
                            let uri = message["params"]["uri"].as_str().unwrap_or_default();
                            if uri == "ui://dashboard/main" {
                                json!({
                                    "contents": [{
                                        "uri": uri,
                                        "mimeType": "text/html;profile=mcp-app",
                                        "text": "<!doctype html><html><body>Dashboard</body></html>",
                                        "_meta": {
                                            "ui": {
                                                "csp": {
                                                    "connectDomains": ["https://api.example.com"]
                                                }
                                            }
                                        }
                                    }]
                                })
                            } else {
                                json!({
                                    "contents": [{
                                        "uri": uri,
                                        "mimeType": "text/markdown",
                                        "text": "# Hello Guide"
                                    }]
                                })
                            }
                        }
                        Some("prompts/list") => json!({
                            "prompts": [{
                                "name": "summarize",
                                "title": "Summarize",
                                "description": "Summarize text",
                                "arguments": [{
                                    "name": "topic",
                                    "description": "Topic name",
                                    "required": true
                                }]
                            }]
                        }),
                        Some("prompts/get") => {
                            let topic = message["params"]["arguments"]["topic"]
                                .as_str()
                                .unwrap_or("general");
                            json!({
                                "description": "Rendered summary prompt",
                                "messages": [{
                                    "role": "user",
                                    "content": { "type": "text", "text": format!("Summarize {topic}") }
                                }]
                            })
                        }
                        _ => continue,
                    };
                    let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                    if write.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let (read, write) = tokio::io::split(client);
    let session = Session::start_with_hooks((read, write), None, Limits::default(), hooks)
        .await
        .unwrap();
    (
        session,
        MockServerControl {
            trigger_list_changed: push_tx,
            server_replies: reply_rx,
            tools_expanded,
        },
    )
}

/// INT-033 & INT-035: End-to-end resources/list, resources/read (including SEP-1865 ui:// app),
/// resources/templates/list, prompts/list, prompts/get, and notifications/tools/list_changed refresh.
#[tokio::test]
async fn session_supports_resources_prompts_templates_and_list_change_refresh() {
    let (session, control) = start_mock_primitives_server(SessionHooks::default()).await;

    // Initial startup summaries populated from server capabilities.
    assert_eq!(session.resources().len(), 2);
    assert_eq!(session.prompts().len(), 1);
    assert_eq!(session.prompts()[0].name, "summarize");
    assert!(session.prompts()[0].arguments[0].required);

    let templates = session.list_resource_templates().await.unwrap();
    assert_eq!(templates.len(), 1);
    assert_eq!(templates[0].uri_template, "doc://guide/{section}");

    let read = session
        .read_resource("doc://guide/readme", None)
        .await
        .unwrap();
    assert_eq!(read.contents.len(), 1);
    assert!(matches!(
        &read.contents[0],
        ResourceContent::Text { text, .. } if text == "# Hello Guide"
    ));

    // Read a SEP-1865 ui:// MCP App resource and build its strict sandbox boundary (INT-035).
    let app_read = session
        .read_resource("ui://dashboard/main", None)
        .await
        .unwrap();
    let ResourceContent::Text {
        uri,
        mime_type,
        text,
        meta,
    } = &app_read.contents[0]
    else {
        panic!("expected text MCP App HTML");
    };
    let app =
        McpAppResource::validate(uri, mime_type.as_deref(), text.clone(), meta.as_ref()).unwrap();
    let boundary = McpAppSandboxBoundary::build(&app, Default::default()).unwrap();
    assert_eq!(boundary.sandbox_attribute, "allow-scripts");
    assert!(
        boundary
            .content_security_policy
            .contains("connect-src https://api.example.com")
    );

    let mut args = serde_json::Map::new();
    args.insert("topic".into(), json!("rust"));
    let prompt = session
        .get_prompt("summarize", Some(args), None)
        .await
        .unwrap();
    assert_eq!(
        prompt.description.as_deref(),
        Some("Rendered summary prompt")
    );
    assert_eq!(prompt.messages.len(), 1);
    assert_eq!(prompt.messages[0].role, MessageRole::User);
    assert_eq!(
        prompt.messages[0].content,
        Content::Text("Summarize rust".into())
    );

    // Server sends notifications/tools/list_changed; client receives event & refreshes tools.
    let mut rx = session.subscribe_notifications();
    control.tools_expanded.store(true, Ordering::SeqCst);
    control
        .trigger_list_changed
        .send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed"
        }))
        .unwrap();
    let evt = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evt, ServerNotificationEvent::ToolsListChanged);

    let refreshed = session.refresh_tools().await.unwrap();
    assert_eq!(refreshed.len(), 2);
    assert_eq!(session.current_tools().len(), 2);
    session.stop();
}

/// INT-033: Without hooks, sampling is denied and elicitation is declined by default;
/// with explicit policy-gated hooks, both requests route cleanly.
#[tokio::test]
async fn server_initiated_sampling_and_elicitation_default_deny_and_hook_dispatch() {
    // 1. Default session without hooks refuses sampling and declines elicitation.
    let (default_session, mut default_ctrl) =
        start_mock_primitives_server(SessionHooks::default()).await;
    // Keep one tool call in flight per SEP-2260 so server-to-client requests are associated.
    let default_call = default_session.call("ping", serde_json::Map::new(), None);
    tokio::pin!(default_call);
    tokio::time::timeout(Duration::from_millis(20), &mut default_call)
        .await
        .ignore();
    default_ctrl
        .trigger_list_changed
        .send(json!({
            "jsonrpc": "2.0",
            "id": 41,
            "method": "sampling/createMessage",
            "params": {
                "messages": [{ "role": "user", "content": { "type": "text", "text": "hi" } }],
                "maxTokens": 32
            }
        }))
        .unwrap();
    let sampling_err =
        tokio::time::timeout(Duration::from_secs(5), default_ctrl.server_replies.recv())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(sampling_err["id"], 41);
    assert!(
        sampling_err.get("error").is_some(),
        "default session must refuse sampling: {sampling_err}"
    );

    default_ctrl
        .trigger_list_changed
        .send(json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "elicitation/create",
            "params": {
                "mode": "form",
                "message": "Enter token?",
                "requestedSchema": { "type": "object", "properties": {} }
            }
        }))
        .unwrap();
    let elicit_default =
        tokio::time::timeout(Duration::from_secs(5), default_ctrl.server_replies.recv())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(elicit_default["id"], 42);
    assert_eq!(
        elicit_default["result"]["action"], "decline",
        "default session must decline elicitation: {elicit_default}"
    );
    default_session.stop();

    // 2. Session with explicit policy-gated hooks routes sampling and elicitation.
    struct TestSampling {
        model_id: String,
    }
    impl SamplingHandler for TestSampling {
        fn create_message(
            &self,
            request: SamplingRequest,
        ) -> BoxFuture<'static, Result<SamplingResponse, McpError>> {
            let model_id = self.model_id.clone();
            Box::pin(async move {
                if request.max_tokens > 100 {
                    return Err(McpError::SamplingBudgetExceeded {
                        requested: request.max_tokens,
                        limit: 100,
                    });
                }
                Ok(SamplingResponse {
                    model: model_id,
                    role: MessageRole::Assistant,
                    content: Content::Text("approved-sample".into()),
                    stop_reason: Some("endTurn".into()),
                })
            })
        }
    }

    struct TestElicitation;
    impl ElicitationHandler for TestElicitation {
        fn elicit(
            &self,
            _request: ElicitationRequest,
        ) -> BoxFuture<'static, Result<ElicitationResponse, McpError>> {
            Box::pin(async {
                Ok(ElicitationResponse {
                    action: ElicitationAction::Accept,
                    content: Some(json!({ "confirmed": true })),
                })
            })
        }
    }

    let model_id = format!("m-{}", uuid::Uuid::new_v4().simple());
    let hooks = SessionHooks {
        sampling: Some(Arc::new(TestSampling {
            model_id: model_id.clone(),
        })),
        elicitation: Some(Arc::new(TestElicitation)),
    };
    let (hooked_session, mut hooked_ctrl) = start_mock_primitives_server(hooks).await;
    // Keep one tool call in flight per SEP-2260 so server-to-client requests are associated.
    let hooked_call = hooked_session.call("ping", serde_json::Map::new(), None);
    tokio::pin!(hooked_call);
    tokio::time::timeout(Duration::from_millis(20), &mut hooked_call)
        .await
        .ignore();

    // Over-budget sampling request is rejected by the handler.
    hooked_ctrl
        .trigger_list_changed
        .send(json!({
            "jsonrpc": "2.0",
            "id": 50,
            "method": "sampling/createMessage",
            "params": {
                "messages": [{ "role": "user", "content": { "type": "text", "text": "too big" } }],
                "maxTokens": 999
            }
        }))
        .unwrap();
    let over = tokio::time::timeout(Duration::from_secs(5), hooked_ctrl.server_replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(over["id"], 50);
    assert!(over.get("error").is_some());

    // Policy-approved sampling request succeeds with the permitted runtime model ID.
    hooked_ctrl
        .trigger_list_changed
        .send(json!({
            "jsonrpc": "2.0",
            "id": 51,
            "method": "sampling/createMessage",
            "params": {
                "messages": [{ "role": "user", "content": { "type": "text", "text": "hello" } }],
                "maxTokens": 50
            }
        }))
        .unwrap();
    let ok_sample = tokio::time::timeout(Duration::from_secs(5), hooked_ctrl.server_replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ok_sample["id"], 51);
    assert_eq!(ok_sample["result"]["model"], model_id);
    assert_eq!(ok_sample["result"]["content"]["text"], "approved-sample");

    // User-bridged elicitation request returns the user's explicit acceptance.
    hooked_ctrl
        .trigger_list_changed
        .send(json!({
            "jsonrpc": "2.0",
            "id": 52,
            "method": "elicitation/create",
            "params": {
                "mode": "form",
                "message": "Confirm action?",
                "requestedSchema": {
                    "type": "object",
                    "properties": { "confirmed": { "type": "boolean" } }
                }
            }
        }))
        .unwrap();
    let ok_elicit = tokio::time::timeout(Duration::from_secs(5), hooked_ctrl.server_replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ok_elicit["id"], 52);
    assert_eq!(ok_elicit["result"]["action"], "accept");
    assert_eq!(ok_elicit["result"]["content"]["confirmed"], true);
    hooked_session.stop();
}
