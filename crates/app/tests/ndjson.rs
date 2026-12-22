//! Real-binary integration tests for headless NDJSON streaming (`INT-019`).
#![cfg(unix)]
#![forbid(unsafe_code)]
mod support;

use a206_core::{Command as GatewayCommand, Mode, ModelKey, ProviderConfig, Reply};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use support::{App, TIMEOUT, capture, gateway_call};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

struct TestServer(tokio::task::JoinHandle<()>);
impl Drop for TestServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn start_mock_provider(replies: Vec<String>) -> Result<(TestServer, String, String)> {
    let model_id = format!("model-{}", Uuid::new_v4().simple());
    let replies = Arc::new(replies);
    let call_index = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;

    let models_model = model_id.clone();
    let chat_model = model_id.clone();
    let api = axum::Router::new()
        .route(
            "/v1/models",
            axum::routing::get(move || {
                let model = models_model.clone();
                async move {
                    axum::Json(json!({
                        "data": [{ "id": model, "context_length": 32768 }]
                    }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            axum::routing::post(move || {
                let model = chat_model.clone();
                let replies = replies.clone();
                let call_index = call_index.clone();
                async move {
                    let idx = call_index.fetch_add(1, Ordering::SeqCst);
                    let content = replies
                        .get(idx)
                        .or_else(|| replies.last())
                        .cloned()
                        .unwrap_or_default();
                    let chunk1 = json!({
                        "id": format!("chatcmpl-{}", Uuid::new_v4().simple()),
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": { "role": "assistant", "content": content },
                            "finish_reason": null
                        }]
                    });
                    let chunk2 = json!({
                        "id": format!("chatcmpl-{}", Uuid::new_v4().simple()),
                        "object": "chat.completion.chunk",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 10,
                            "completion_tokens": 5,
                            "total_tokens": 15
                        }
                    });
                    let body = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        body,
                    )
                }
            }),
        );

    let handle = tokio::spawn(async move {
        let _serve = axum::serve(listener, api).await;
    });
    Ok((TestServer(handle), format!("http://{address}/v1"), model_id))
}

async fn setup_thread_with_provider(app: &App, base_url: String, model_id: String) -> Result<Uuid> {
    let mut settings = app.snapshot().await?.settings;
    let provider_id = Uuid::new_v4();
    settings.providers.push(ProviderConfig {
        id: provider_id,
        label: format!("provider-{}", Uuid::new_v4().simple()),
        base_url,
        credential: None,
        api: Default::default(),
        shared: false,
    });
    ensure!(
        gateway_call(&app.root, GatewayCommand::SaveSettings(Box::new(settings))).await?
            == Reply::Ok
    );
    let _catalog = gateway_call(
        &app.root,
        GatewayCommand::RefreshCatalog {
            provider: provider_id,
        },
    )
    .await?;
    let Reply::Thread(thread) = gateway_call(
        &app.root,
        GatewayCommand::CreateThread {
            title: format!("ndjson-{}", Uuid::new_v4().simple()),
            mode: Mode::Chat,
        },
    )
    .await?
    else {
        anyhow::bail!("expected Reply::Thread");
    };
    let _updated = gateway_call(
        &app.root,
        GatewayCommand::ConfigureThread {
            id: thread.id,
            mode: Mode::Chat,
            model: Some(ModelKey {
                provider: provider_id,
                model: model_id,
            }),
            subagent_models: Default::default(),
        },
    )
    .await?;
    Ok(thread.id)
}

/// Regression test for PR #387 findings 1, 4, and 6 against the real `agent206` binary:
/// - Finding 1: exiting promptly with non-zero status on schema failure while stdin stays open.
/// - Finding 4: rejecting `--input-format stream-json` with default TOML output, and running two
///   successful turns in `--input-format stream-json --output-format stream-json`.
/// - Finding 6: exiting non-zero when a control command (`steer`) is rejected by the gateway.
#[tokio::test]
async fn ndjson_real_binary_open_stdin_exit_multi_turn_and_rejected_control() -> Result<()> {
    let directory = tempfile::Builder::new().prefix("a206-ndjson-").tempdir()?;
    let schema_path = directory.path().join("result.schema.json");
    std::fs::write(
        &schema_path,
        r#"{"type":"object","required":["answer"],"additionalProperties":false,"properties":{"answer":{"type":"string"}}}"#,
    )?;

    let (_server, base_url, model_id) = start_mock_provider(vec![
        // Turn 1: fails schema validation (`answer` is integer, not string).
        r#"{"answer":123}"#.into(),
        // Turns 2 & 3: succeed for multi-turn test.
        r#"{"answer":"first"}"#.into(),
        r#"{"answer":"second"}"#.into(),
    ])
    .await?;

    let mut app = App::start(directory, BTreeMap::new()).await?;
    let thread_id = setup_thread_with_provider(&app, base_url, model_id).await?;
    let thread_str = thread_id.to_string();
    let schema_str = schema_path.to_str().context("schema path must be UTF-8")?;

    // 1. Finding 1: schema failure with stdin write pipe kept OPEN until AFTER the child exits.
    {
        let mut child = app
            .command(&[
                "chat",
                &thread_str,
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--json-schema",
                schema_str,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().context("missing child stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().context("missing child stdout")?);

        stdin
            .write_all(b"{\"type\":\"user_message\",\"text\":\"return json\"}\n")
            .await?;
        stdin.flush().await?;

        let mut saw_error = false;
        let mut saw_turn_complete = false;
        tokio::time::timeout(TIMEOUT, async {
            loop {
                let mut line = String::new();
                let n = stdout.read_line(&mut line).await?;
                if n == 0 {
                    break;
                }
                let event: Value = serde_json::from_str(line.trim())?;
                if event["type"] == "turn_complete" {
                    saw_turn_complete = true;
                }
                if event["type"] == "error" {
                    saw_error = true;
                    break;
                }
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("timed out waiting for error event")??;

        ensure!(
            saw_error,
            "expected structured error event on schema mismatch"
        );
        ensure!(
            !saw_turn_complete,
            "must not emit turn_complete on schema mismatch"
        );

        // Keep `stdin` alive and open while awaiting process exit!
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .context("agent206 hung at shutdown while stdin pipe remained open")??;
        ensure!(
            !status.success(),
            "expected non-zero exit after schema validation failure, got {status}"
        );
        // Only drop stdin AFTER asserting the child already exited.
        drop(stdin);
    }

    // 2. Finding 4a: `--input-format stream-json` without `--output-format stream-json` is rejected.
    {
        let output =
            capture(app.command(&["chat", &thread_str, "--input-format", "stream-json"])).await?;
        ensure!(
            !output.status.success(),
            "stream-json input with default text output must fail"
        );
    }

    // 3. Finding 4b: two successful turns in `--input-format stream-json --output-format stream-json`.
    {
        let input = concat!(
            "{\"type\":\"user_message\",\"text\":\"turn one\"}\n",
            "{\"type\":\"user_message\",\"text\":\"turn two\"}\n"
        );
        let output = support::capture_input(
            app.command(&[
                "chat",
                &thread_str,
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--json-schema",
                schema_str,
            ]),
            Some(input.as_bytes()),
        )
        .await?;
        ensure!(
            output.status.success(),
            "two-turn stream-json failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let events: Vec<Value> = String::from_utf8(output.stdout)?
            .lines()
            .map(|l| serde_json::from_str(l).context("invalid NDJSON line"))
            .collect::<Result<_>>()?;
        let completed: Vec<&Value> = events
            .iter()
            .filter(|e| e["type"] == "turn_complete")
            .collect();
        ensure!(
            completed.len() == 2,
            "expected 2 turn_complete events: {events:?}"
        );
        ensure!(completed[0]["structured_output"] == json!({"answer": "first"}));
        ensure!(completed[1]["structured_output"] == json!({"answer": "second"}));
    }

    // 4. Finding 6: rejected steer on idle thread emits error event and exits non-zero.
    {
        let output = support::capture_input(
            app.command(&[
                "chat",
                &thread_str,
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ]),
            Some(b"{\"type\":\"steer\",\"text\":\"no active run\"}\n"),
        )
        .await?;
        ensure!(
            !output.status.success(),
            "rejected steer must exit non-zero"
        );
        let events: Vec<Value> = String::from_utf8(output.stdout)?
            .lines()
            .map(|l| serde_json::from_str(l).context("invalid NDJSON line"))
            .collect::<Result<_>>()?;
        let errors: Vec<&Value> = events.iter().filter(|e| e["type"] == "error").collect();
        ensure!(
            errors.len() == 1,
            "expected exactly 1 error event: {events:?}"
        );
        ensure!(errors[0]["error"]["kind"] == json!("Conflict"));
    }

    app.shutdown().await?;
    Ok(())
}
