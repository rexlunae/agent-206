//! Session startup against a scripted in-memory server: which catalogs are
//! listed, what a failed optional catalog does to the session, and what the
//! server announces while the client is still starting.
use a206_mcp::{Limits, McpError, ServerNotificationEvent, Session};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// How the scripted server behaves.
#[derive(Clone, Default)]
struct Script {
    tools: bool,
    resources: usize,
    resources_capability: bool,
    prompts_capability: bool,
    /// Announces a tool change just before answering `resources/list`.
    announce_tools_before_resources: bool,
}

/// Starts a session on `script`; also returns the methods the server saw.
async fn start(
    script: Script,
    limits: Limits,
) -> (Result<Session, McpError>, Arc<Mutex<Vec<String>>>) {
    let (client, server) = tokio::io::duplex(1 << 20);
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let methods = seen.clone();
    // Detached on purpose: it ends when the client side of the pipe closes.
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = tokio::io::BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let (Some(id), Some(method)) = (
                message.get("id").cloned(),
                message["method"].as_str().map(str::to_owned),
            ) else {
                continue;
            };
            methods.lock().unwrap().push(method.clone());
            let mut capabilities = serde_json::Map::new();
            if script.tools {
                capabilities.insert("tools".into(), json!({}));
            }
            if script.resources_capability {
                capabilities.insert("resources".into(), json!({}));
            }
            if script.prompts_capability {
                capabilities.insert("prompts".into(), json!({}));
            }
            let reply = match method.as_str() {
                "initialize" => Ok(json!({
                    "protocolVersion": message["params"]["protocolVersion"],
                    "capabilities": capabilities,
                    "serverInfo": {"name": "scripted", "version": "1"},
                })),
                "tools/list" if script.tools => Ok(json!({"tools": [
                    {"name": "search", "inputSchema": {"type": "object"}}
                ]})),
                "resources/list" => {
                    if script.announce_tools_before_resources {
                        let change = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/tools/list_changed",
                        });
                        write
                            .write_all(format!("{change}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                    let resources: Vec<Value> = (0..script.resources)
                        .map(|n| json!({"uri": format!("file:///{n}"), "name": n.to_string()}))
                        .collect();
                    Ok(json!({"resources": resources}))
                }
                "prompts/list" => Ok(json!({"prompts": []})),
                // What a server without tools answers `tools/list` with.
                _ => Err(json!({"code": -32601, "message": "method not found"})),
            };
            let response = match reply {
                Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
            };
            write
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let (read, write) = tokio::io::split(client);
    (Session::start((read, write), None, limits).await, seen)
}

#[tokio::test]
async fn a_server_without_tools_connects_and_is_never_asked_for_them() {
    let (session, seen) = start(
        Script {
            resources_capability: true,
            resources: 2,
            ..Script::default()
        },
        Limits::default(),
    )
    .await;
    let session = session.expect("a resource-only server connects");
    assert!(session.tools().is_empty());
    assert_eq!(session.resources().len(), 2);
    assert!(session.take_catalog_failures().resources.is_none());
    let seen = seen.lock().unwrap();
    assert!(seen.contains(&"resources/list".to_owned()));
    assert!(!seen.contains(&"tools/list".to_owned()));
    session.stop();
}

#[tokio::test]
async fn a_prompt_only_server_connects() {
    let (session, seen) = start(
        Script {
            prompts_capability: true,
            ..Script::default()
        },
        Limits::default(),
    )
    .await;
    let session = session.expect("a prompt-only server connects");
    assert!(session.tools().is_empty());
    assert!(seen.lock().unwrap().contains(&"prompts/list".to_owned()));
    session.stop();
}

#[tokio::test]
async fn a_server_advertising_tools_still_fails_startup_when_listing_them_fails() {
    // The tools capability is advertised, but the server refuses to list.
    let (client, server) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = tokio::io::BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let Some(id) = message.get("id").cloned() else {
                continue;
            };
            let response = if message["method"] == "initialize" {
                json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": message["params"]["protocolVersion"],
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "broken", "version": "1"},
                }})
            } else {
                json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32603, "message": "internal error"}})
            };
            write
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let (read, write) = tokio::io::split(client);
    let result = Session::start((read, write), None, Limits::default()).await;
    assert!(matches!(result, Err(McpError::Service(_))));
}

#[tokio::test]
async fn an_oversized_resource_catalog_keeps_the_tools_and_reports_the_failure() {
    let limits = Limits::default();
    let (session, _) = start(
        Script {
            tools: true,
            resources_capability: true,
            resources: limits.max_resources + 1,
            ..Script::default()
        },
        limits,
    )
    .await;
    let session = session.expect("a catalog over the bound does not fail the connection");
    assert_eq!(
        session
            .tools()
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["search"]
    );
    assert!(session.resources().is_empty());
    let failures = session.take_catalog_failures();
    assert!(matches!(
        failures.resources,
        Some(McpError::TooManyResources { limit }) if limit == limits.max_resources
    ));
    assert!(failures.prompts.is_none());
    assert!(
        session.take_catalog_failures().resources.is_none(),
        "a failure is handed over once"
    );
    // The explicit listing still refuses, with the same typed error.
    assert!(matches!(
        session.list_resources().await,
        Err(McpError::TooManyResources { .. })
    ));
    session.stop();
}

#[tokio::test]
async fn a_tool_change_announced_during_startup_is_kept_for_the_first_subscriber() {
    let (session, _) = start(
        Script {
            tools: true,
            resources_capability: true,
            resources: 1,
            announce_tools_before_resources: true,
            ..Script::default()
        },
        Limits::default(),
    )
    .await;
    let session = session.unwrap();
    let mut live = session.subscribe_notifications();
    assert_eq!(
        session.take_startup_invalidations(),
        [ServerNotificationEvent::ToolsListChanged]
    );
    assert!(
        session.take_startup_invalidations().is_empty(),
        "startup changes are handed over once"
    );
    assert!(
        live.try_recv().is_err(),
        "the live feed starts after startup"
    );
    session.stop();
}
