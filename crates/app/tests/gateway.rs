//! Real gateway lifecycle tests: no mocked process state or launcher.
#![cfg(unix)]
#![forbid(unsafe_code)]
mod support;
use a206_core::{Command, GatewayAction, GatewayPhase, GatewayReport, Reply};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, process::Stdio};
use support::{App, TIMEOUT, capture};
use tokio::io::{AsyncBufReadExt, BufReader};

struct TestServer(tokio::task::JoinHandle<()>);
impl Drop for TestServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn command_reply(bytes: &[u8]) -> Result<Reply> {
    let mut decoder = a206_protocol::Decoder::default();
    let mut messages = decoder.feed::<a206_protocol::Response<Reply>>(bytes)?;
    decoder.finish()?;
    ensure!(messages.len() == 1);
    Ok(messages.remove(0).body)
}

async fn report(app: &App, action: &str) -> Result<GatewayReport> {
    Ok(toml::from_str(&app.cli(&["gateway", action]).await?)?)
}

async fn socket_request(app: &App, id: uuid::Uuid, body: Command) -> Result<Reply> {
    let mut socket = tokio::net::UnixStream::connect(app.root.join("gateway.sock")).await?;
    a206_runtime::transport::write_frame(&mut socket, &a206_protocol::Request { id, body }).await?;
    let response = tokio::time::timeout(
        TIMEOUT,
        a206_runtime::transport::read_frame::<a206_protocol::Response<Reply>>(&mut socket),
    )
    .await??
    .context("missing socket reply")?;
    ensure!(response.id == id);
    Ok(response.body)
}

#[tokio::test]
async fn clients_require_gateway_setup_before_connecting() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("unconfigured");
    let command = |args: &[&str]| {
        let mut command = tokio::process::Command::new(support::binary().unwrap());
        command.arg("--data-dir").arg(&root).args(args);
        command
    };
    for args in [
        vec!["snapshot"],
        vec!["status"],
        vec!["gateway", "start"],
        vec!["gateway", "status"],
    ] {
        let output = capture(command(&args)).await?;
        ensure!(!output.status.success(), "{args:?} ran without setup");
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(stderr.contains("gateway setup"), "{args:?}: {stderr}");
        ensure!(
            !root.join("gateway.sock").exists(),
            "{args:?} started a gateway"
        );
    }
    // A malformed endpoint is refused before anything is saved or run.
    let output = capture(command(&[
        "gateway",
        "setup",
        "--ssh",
        "ssh://-oProxyCommand=x",
    ]))
    .await?;
    ensure!(!output.status.success());
    ensure!(!root.join("connection.toml").exists());
    support::checked(capture(command(&["gateway", "setup", "--local"])).await?)?;
    let started: GatewayReport = toml::from_str(&support::checked(
        capture(command(&["gateway", "start"])).await?,
    )?)?;
    ensure!(started.phase == GatewayPhase::Running, "{started:?}");
    support::checked(capture(command(&["gateway", "stop"])).await?)?;
    Ok(())
}

#[tokio::test]
async fn named_gateways_are_listed_chosen_with_gateway_and_kept_apart() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("named");
    let command = |args: &[&str]| {
        let mut command = tokio::process::Command::new(support::binary().unwrap());
        command.arg("--data-dir").arg(&root).args(args);
        command
    };
    support::checked(capture(command(&["gateway", "setup", "--local", "--name", "home"])).await?)?;
    // An SSH gateway is verified when set up; the profile file is what a
    // verified setup leaves behind.
    let lab = format!("ssh://u{}@lab.test", uuid::Uuid::new_v4().simple());
    a206_runtime::connection::save_target(
        &root,
        Some("lab"),
        a206_core::GatewayTarget::Ssh {
            endpoint: lab.clone(),
        },
    )?;
    let list = support::checked(capture(command(&["gateway", "list"])).await?)?;
    ensure!(
        list == format!("home  on this computer  (default)\nlab  {lab}\n"),
        "{list}"
    );
    // A named gateway is the one a command reaches.
    let started: GatewayReport = toml::from_str(&support::checked(
        capture(command(&["--gateway", "home", "gateway", "start"])).await?,
    )?)?;
    ensure!(started.phase == GatewayPhase::Running, "{started:?}");
    support::checked(capture(command(&["gateway", "stop", "--gateway", "home"])).await?)?;
    // An unknown name is refused, naming the ones there are, and starts nothing.
    let output = capture(command(&["--gateway", "attic", "gateway", "start"])).await?;
    ensure!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        stderr.contains("no gateway is named \"attic\"") && stderr.contains("home, lab"),
        "{stderr}"
    );
    for args in [
        vec!["--gateway", "lab", "--remote", lab.as_str(), "status"],
        vec!["--gateway", "lab", "gateway", "list"],
        vec!["--gateway", "lab", "web", "--static-dir", "."],
    ] {
        let output = capture(command(&args)).await?;
        ensure!(!output.status.success(), "{args:?} ran");
    }
    // The vault commands reach this computer's vault only, so a named
    // gateway is refused before any vault is asked.
    #[cfg(unix)]
    {
        let output = capture(command(&["--gateway", "lab", "vault", "status"])).await?;
        ensure!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(stderr.contains("this computer's vault"), "{stderr}");
    }
    // The default moves; the default is never forgotten.
    support::checked(capture(command(&["gateway", "default", "lab"])).await?)?;
    let list = support::checked(capture(command(&["gateway", "list"])).await?)?;
    ensure!(
        list == format!("lab  {lab}  (default)\nhome  on this computer\n"),
        "{list}"
    );
    let output = capture(command(&["gateway", "forget", "lab"])).await?;
    ensure!(!output.status.success());
    support::checked(capture(command(&["gateway", "default", "home"])).await?)?;
    support::checked(capture(command(&["gateway", "forget", "lab"])).await?)?;
    let list = support::checked(capture(command(&["gateway", "list"])).await?)?;
    ensure!(list == "home  on this computer  (default)\n", "{list}");
    Ok(())
}

#[tokio::test]
async fn stop_persists_for_a_fresh_offline_profile() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("fresh");
    support::configure_local(&root)?;
    let command = |args: &[&str]| {
        let mut command = tokio::process::Command::new(support::binary().unwrap());
        command.arg("--data-dir").arg(&root).args(args);
        command
    };
    let stopped: GatewayReport = toml::from_str(&support::checked(
        capture(command(&["gateway", "stop"])).await?,
    )?)?;
    ensure!(stopped.phase == GatewayPhase::Stopped && stopped.error.is_none());
    ensure!(root.join("gateway.stopped").exists());
    for args in [vec!["snapshot"], vec!["gateway", "--daemon"]] {
        ensure!(!capture(command(&args)).await?.status.success());
        ensure!(!root.join("gateway.sock").exists());
    }
    let status: GatewayReport = toml::from_str(&support::checked(
        capture(command(&["gateway", "status"])).await?,
    )?)?;
    ensure!(status.phase == GatewayPhase::Stopped && status.error.is_none());
    Ok(())
}

#[tokio::test]
async fn stop_upgrades_legacy_gateways_without_requiring_new_status() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("legacy");
    let owner = a206_runtime::gateway::Gateway::open(&root)?;
    support::configure_local(&root)?;
    let path = root.join("gateway.sock");
    let listener = tokio::net::UnixListener::bind(&path)?;
    // Model the old wire boundary: an unknown status variant closes its
    // connection, but the established Shutdown request is still supported.
    let _legacy = TestServer(tokio::spawn(async move {
        let _owner = owner;
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request =
                a206_runtime::transport::read_frame::<a206_protocol::Request<Command>>(&mut socket)
                    .await
                    .unwrap();
            if let Some(request) = request
                && matches!(request.body, Command::Shutdown)
            {
                a206_runtime::transport::write_frame(
                    &mut socket,
                    &a206_protocol::Response {
                        id: request.id,
                        body: Reply::Ok,
                    },
                )
                .await
                .unwrap();
                break;
            }
        }
        drop(listener);
        std::fs::remove_file(path).unwrap();
    }));
    let mut command = tokio::process::Command::new(support::binary()?);
    command
        .arg("--data-dir")
        .arg(&root)
        .args(["gateway", "stop"]);
    let stopped: GatewayReport = toml::from_str(&support::checked(capture(command).await?)?)?;
    ensure!(stopped.phase == GatewayPhase::Stopped && stopped.error.is_none());
    ensure!(root.join("gateway.stopped").exists());
    ensure!(!root.join("gateway.sock").exists());
    Ok(())
}

#[tokio::test]
async fn replayed_shutdown_does_not_stop_a_restarted_process() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    let original = report(&app, "status").await?.info.unwrap().pid;
    let id = uuid::Uuid::new_v4();
    ensure!(socket_request(&app, id, Command::Shutdown).await? == Reply::Ok);
    // Idempotent stop also waits for the previous process to release its lock.
    ensure!(report(&app, "stop").await?.phase == GatewayPhase::Stopped);
    let restarted = report(&app, "start").await?.info.unwrap().pid;
    ensure!(restarted != original);
    ensure!(!app.root.join("gateway.stopped").exists());
    ensure!(socket_request(&app, id, Command::Shutdown).await? == Reply::Ok);
    for _ in 0..3 {
        ensure!(report(&app, "status").await?.info.unwrap().pid == restarted);
        ensure!(!app.root.join("gateway.stopped").exists());
        app.snapshot().await?;
    }
    app.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn concurrent_cli_stops_all_acknowledge_the_stopped_profile() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    for _ in 0..3 {
        let stops = tokio::join!(
            report(&app, "stop"),
            report(&app, "stop"),
            report(&app, "stop"),
            report(&app, "stop")
        );
        for stopped in [stops.0?, stops.1?, stops.2?, stops.3?] {
            ensure!(stopped.phase == GatewayPhase::Stopped && stopped.error.is_none());
        }
        ensure!(app.root.join("gateway.stopped").exists());
        ensure!(report(&app, "start").await?.phase == GatewayPhase::Running);
    }
    app.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn stop_stays_stopped_and_restart_preserves_profile() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    app.cli(&["new", "Lifecycle persistence"]).await?;
    use std::os::unix::fs::PermissionsExt;
    ensure!(std::fs::metadata(&app.root)?.permissions().mode() & 0o777 == 0o700);
    ensure!(
        std::fs::metadata(app.root.join("gateway.sock"))?
            .permissions()
            .mode()
            & 0o777
            == 0o600
    );
    let original = report(&app, "status").await?;
    let pid = original.info.context("missing process info")?.pid;
    let status: toml::Value = toml::from_str(&app.cli(&["status"]).await?)?;
    ensure!(status["workspace"]["conversations"].as_integer() == Some(1));
    ensure!(
        report(&app, "start").await?.info.unwrap().pid == pid,
        "start replaced an existing service"
    );
    ensure!(report(&app, "reconnect").await?.info.unwrap().pid == pid);

    // Hold another client's connection open across stop.
    let mut peer = app
        .command(&["gateway", "--stdio", "--no-start"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = peer.stdin.take().unwrap();
    let mut output = peer.stdout.take().unwrap();
    a206_runtime::transport::write_frame(
        &mut input,
        &a206_protocol::Request {
            id: uuid::Uuid::new_v4(),
            body: a206_core::Command::Snapshot,
        },
    )
    .await?;
    let first = tokio::time::timeout(
        TIMEOUT,
        a206_runtime::transport::read_frame::<a206_protocol::Response<a206_core::Reply>>(
            &mut output,
        ),
    )
    .await??;
    ensure!(first.is_some());
    ensure!(report(&app, "stop").await?.phase == GatewayPhase::Stopped);
    let status: toml::Value = toml::from_str(&app.cli(&["status"]).await?)?;
    ensure!(status["gateway"]["phase"].as_str() == Some("Stopped"));
    ensure!(
        status.get("workspace").is_none(),
        "offline counts were fabricated"
    );
    tokio::time::timeout(TIMEOUT, peer.wait()).await??;
    for _ in 0..3 {
        ensure!(report(&app, "status").await?.phase == GatewayPhase::Stopped);
        ensure!(
            !capture(app.command(&["snapshot"])).await?.status.success(),
            "ordinary request restarted the service"
        );
        ensure!(!app.root.join("gateway.sock").exists());
    }
    ensure!(
        !capture(app.command(&["gateway", "--daemon"]))
            .await?
            .status
            .success(),
        "an automatic daemon starter overrode deliberate stop"
    );
    ensure!(!app.root.join("gateway.sock").exists());
    let restarted = report(&app, "restart").await?;
    ensure!(restarted.phase == GatewayPhase::Running);
    ensure!(restarted.info.unwrap().pid != pid);
    ensure!(
        app.snapshot()
            .await?
            .threads
            .iter()
            .any(|thread| thread.title == "Lifecycle persistence")
    );
    ensure!(report(&app, "restart").await?.phase == GatewayPhase::Running);
    app.shutdown().await?;
    // An absent service with an existing profile (for example after a crash)
    // must gain the same durable stop intent as a fresh profile.
    std::fs::remove_file(app.root.join("gateway.stopped"))?;
    ensure!(report(&app, "stop").await?.phase == GatewayPhase::Stopped);
    ensure!(app.root.join("gateway.stopped").exists());
    ensure!(!capture(app.command(&["snapshot"])).await?.status.success());
    Ok(())
}

#[tokio::test]
async fn web_controls_require_authority_and_deduplicate_restart() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    let static_dir = tempfile::tempdir()?;
    std::fs::write(
        static_dir.path().join("index.html"),
        "<!doctype html><title>Gateway test</title>",
    )?;
    let mut server = app
        .command(&[
            "web",
            "--static-dir",
            static_dir.path().to_str().unwrap(),
            "--port",
            "0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut line = String::new();
    tokio::time::timeout(
        TIMEOUT,
        BufReader::new(server.stdout.take().unwrap()).read_line(&mut line),
    )
    .await??;
    let bootstrap = line
        .strip_prefix("Open ")
        .and_then(|line| line.split_whitespace().next())
        .context("missing bootstrap URL")?;
    let url = reqwest::Url::parse(bootstrap)?;
    let origin = url.origin().ascii_serialization();
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = http.get(bootstrap).send().await?;
    let token = response
        .headers()
        .get("location")
        .context("missing authorization redirect")?
        .to_str()?
        .strip_prefix("/#a206=")
        .context("missing session")?
        .to_owned();
    let request = a206_protocol::Request {
        id: uuid::Uuid::new_v4(),
        body: GatewayAction::Restart,
    };
    let bytes = a206_protocol::encode(&request)?;
    for bad_origin in [None, Some("http://127.0.0.1:1")] {
        let mut post = http
            .post(format!("{origin}/api/gateway"))
            .bearer_auth(&token)
            .header("Content-Type", "application/msgpack")
            .body(bytes.clone());
        if let Some(value) = bad_origin {
            post = post.header("Origin", value);
        }
        ensure!(post.send().await?.status() == reqwest::StatusCode::FORBIDDEN);
    }
    let send = |id, action| {
        http.post(format!("{origin}/api/gateway"))
            .bearer_auth(&token)
            .header("Origin", &origin)
            .header("Content-Type", "application/msgpack")
            .body(a206_protocol::encode(&a206_protocol::Request { id, body: action }).unwrap())
    };
    let decode = |bytes: &[u8]| -> Result<a206_protocol::Response<GatewayReport>> {
        let mut decoder = a206_protocol::Decoder::default();
        let mut messages = decoder.feed(bytes)?;
        decoder.finish()?;
        ensure!(messages.len() == 1);
        Ok(messages.remove(0))
    };
    let first = decode(
        &send(request.id, request.body)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?,
    )?;
    ensure!(first.id == request.id);
    ensure!(
        first.body.phase == GatewayPhase::Running,
        "{:?}",
        first.body.error
    );
    let duplicate = decode(
        &send(request.id, request.body)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?,
    )?;
    ensure!(
        duplicate.body == first.body,
        "duplicate restart executed again"
    );
    ensure!(
        send(request.id, GatewayAction::Stop).send().await?.status()
            == reqwest::StatusCode::CONFLICT
    );

    // Hold an actual API catalog request across repeated Start and a failed
    // shutdown deadline. Its pending reply must survive, and failed shutdown
    // must restore the running process's ability to accept ordinary commands.
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let api_model = uuid::Uuid::new_v4().to_string();
    let api_context = (uuid::Uuid::new_v4().as_u128() % 100_000 + 1) as u64;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let api = axum::Router::new().route(
        "/v1/models",
        axum::routing::get({
            let entered = entered.clone();
            let release = release.clone();
            let model = api_model.clone();
            move || {
                let entered = entered.clone();
                let release = release.clone();
                let model = model.clone();
                async move {
                    entered.notify_one();
                    let _permit = release.acquire().await.unwrap();
                    axum::Json(serde_json::json!({"data":[{
                        "id": model, "context_length": api_context
                    }]}))
                }
            }
        }),
    );
    let _api = TestServer(tokio::spawn(async move {
        axum::serve(listener, api).await.unwrap();
    }));
    let mut settings = app.snapshot().await?.settings;
    let provider = uuid::Uuid::new_v4();
    settings.providers.push(a206_core::ProviderConfig {
        id: provider,
        label: uuid::Uuid::new_v4().to_string(),
        base_url: format!("http://{address}/v1"),
        credential: None,
        api: Default::default(),
        shared: false,
    });
    ensure!(
        socket_request(
            &app,
            uuid::Uuid::new_v4(),
            Command::SaveSettings(Box::new(settings))
        )
        .await?
            == Reply::Ok
    );
    let refresh = http
        .post(format!("{origin}/api/command"))
        .bearer_auth(&token)
        .header("Origin", &origin)
        .header("Content-Type", "application/msgpack")
        .body(a206_protocol::encode(&a206_protocol::Request {
            id: uuid::Uuid::new_v4(),
            body: Command::RefreshCatalog { provider },
        })?);
    let pending = tokio::spawn(async move {
        command_reply(&refresh.send().await?.error_for_status()?.bytes().await?)
    });
    tokio::time::timeout(TIMEOUT, entered.notified()).await?;
    let started = decode(
        &send(uuid::Uuid::new_v4(), GatewayAction::Start)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?,
    )?;
    ensure!(started.body.info.unwrap().pid == first.body.info.as_ref().unwrap().pid);
    ensure!(
        !pending.is_finished(),
        "Start discarded an accepted command's reply"
    );
    let failed_stop = decode(
        &tokio::time::timeout(
            std::time::Duration::from_secs(20),
            send(uuid::Uuid::new_v4(), GatewayAction::Stop).send(),
        )
        .await??
        .error_for_status()?
        .bytes()
        .await?,
    )?;
    ensure!(
        failed_stop
            .body
            .failure
            .as_ref()
            .is_some_and(|error| error.kind == a206_core::ErrorKind::Timeout
                && error.detail().contains("cleanup timed out")),
        "{:?}",
        failed_stop.body.failure
    );
    ensure!(!app.root.join("gateway.stopped").exists());
    let status = report(&app, "status")
        .await?
        .info
        .context("gateway went offline after failed stop")?;
    ensure!(status.pid == first.body.info.as_ref().unwrap().pid);
    ensure!(status.accepting_work == Some(true));
    ensure!(matches!(
        socket_request(
            &app,
            uuid::Uuid::new_v4(),
            Command::CreateThread {
                title: uuid::Uuid::new_v4().to_string(),
                mode: a206_core::Mode::Chat,
            }
        )
        .await?,
        Reply::Thread(_)
    ));

    // Queue stops on independent connections while catalog I/O still holds up
    // cleanup. A following status reply proves each stop frame was accepted.
    // Both acknowledgements must flush before the daemon releases its profile.
    let mut stopping = Vec::new();
    for _ in 0..2 {
        let mut socket = tokio::net::UnixStream::connect(app.root.join("gateway.sock")).await?;
        let shutdown_id = uuid::Uuid::new_v4();
        let status_id = uuid::Uuid::new_v4();
        for (id, body) in [
            (shutdown_id, Command::Shutdown),
            (status_id, Command::GatewayStatus),
        ] {
            a206_runtime::transport::write_frame(&mut socket, &a206_protocol::Request { id, body })
                .await?;
        }
        let status = tokio::time::timeout(
            TIMEOUT,
            a206_runtime::transport::read_frame::<a206_protocol::Response<Reply>>(&mut socket),
        )
        .await??
        .context("missing queued-stop status")?;
        ensure!(status.id == status_id && matches!(status.body, Reply::Gateway(_)));
        stopping.push((shutdown_id, socket));
    }
    release.add_permits(1);
    let Reply::Catalog(catalog) = tokio::time::timeout(TIMEOUT, pending).await??? else {
        anyhow::bail!("pending catalog reply was lost");
    };
    ensure!(catalog.models[0].key.model == api_model);
    ensure!(catalog.models[0].context_limit == Some(api_context));
    for (id, mut socket) in stopping {
        let reply = tokio::time::timeout(
            TIMEOUT,
            a206_runtime::transport::read_frame::<a206_protocol::Response<Reply>>(&mut socket),
        )
        .await??
        .context("lost concurrent stop acknowledgement")?;
        ensure!(reply.id == id && reply.body == Reply::Ok, "{reply:?}");
    }

    let raw_stop = http
        .post(format!("{origin}/api/command"))
        .bearer_auth(&token)
        .header("Origin", &origin)
        .header("Content-Type", "application/msgpack")
        .body(a206_protocol::encode(&a206_protocol::Request {
            id: uuid::Uuid::new_v4(),
            body: a206_core::Command::Shutdown,
        })?)
        .send()
        .await?;
    ensure!(raw_stop.status() == reqwest::StatusCode::FORBIDDEN);
    let stopped = decode(
        &send(uuid::Uuid::new_v4(), GatewayAction::Stop)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?,
    )?;
    ensure!(stopped.body.phase == GatewayPhase::Stopped);
    for _ in 0..3 {
        let status = decode(
            &send(uuid::Uuid::new_v4(), GatewayAction::Status)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?,
        )?;
        ensure!(status.body.phase == GatewayPhase::Stopped);
        ensure!(!app.root.join("gateway.sock").exists());
    }
    let start = decode(
        &send(uuid::Uuid::new_v4(), GatewayAction::Start)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?,
    )?;
    ensure!(start.body.phase == GatewayPhase::Running);
    server.kill().await?;
    app.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn activity_prints_journal_events_as_toml_pages() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    for _ in 0..2 {
        let settings = app.snapshot().await?.settings;
        let reply = socket_request(
            &app,
            uuid::Uuid::new_v4(),
            Command::SaveSettings(Box::new(settings)),
        )
        .await?;
        ensure!(reply == Reply::Ok, "{reply:?}");
    }
    let first: a206_core::ActivityPage =
        toml::from_str(&app.cli(&["activity", "--limit", "1"]).await?)?;
    ensure!(first.more && first.events.len() == 1);
    ensure!(first.events[0].kind == a206_core::EventKind::SettingsChanged);
    let before = first.events[0].sequence.to_string();
    let next: a206_core::ActivityPage = toml::from_str(
        &app.cli(&["activity", "--before", &before, "--limit", "1"])
            .await?,
    )?;
    ensure!(next.events.len() == 1 && next.events[0].sequence < first.events[0].sequence);
    app.shutdown().await
}

#[tokio::test]
async fn project_skills_are_listed_reviewed_and_approved_by_project() -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Skills {
        #[serde(default)]
        skills: Vec<a206_core::SkillSummary>,
    }
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    let (first, second) = (tempfile::tempdir()?, tempfile::tempdir()?);
    // Not UUID-shaped, so the CLI looks the project up by name.
    let name = format!("skills-{}", uuid::Uuid::new_v4().simple());
    let other = format!("skills-{}", uuid::Uuid::new_v4().simple());
    for (project, root) in [(&name, &first), (&other, &second)] {
        let root = root.path().display().to_string();
        app.cli(&["project", project, &root]).await?;
    }
    let body = uuid::Uuid::new_v4().to_string();
    for root in [&first, &second] {
        let dir = root.path().join(".agent206/skills/notes");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: notes\ndescription: Project notes.\n---\n{body}"),
        )?;
    }
    let list = |project: String| {
        let app = &app;
        async move {
            let skills: Skills =
                toml::from_str(&app.cli(&["skills", "list", "--project", &project]).await?)?;
            Ok::<_, anyhow::Error>(skills.skills)
        }
    };
    let listed = list(name.clone()).await?;
    ensure!(listed.len() == 1 && !listed[0].enabled, "{:?}", listed);
    let digest = listed[0].digest.clone().context("digest listed")?;
    let profile: Skills = toml::from_str(&app.cli(&["skills", "list"]).await?)?;
    ensure!(
        profile.skills.is_empty(),
        "project skills are not profile skills"
    );

    let shown = capture(app.command(&["skills", "show", "notes", "--project", &name])).await?;
    ensure!(shown.status.success());
    ensure!(String::from_utf8(shown.stdout)?.ends_with(&body));
    let hint = String::from_utf8(shown.stderr)?;
    ensure!(
        hint.contains(&format!("--digest {digest} --project ")),
        "{hint}"
    );

    app.cli(&[
        "skills",
        "enable",
        "notes",
        "--digest",
        &digest,
        "--project",
        &name,
    ])
    .await?;
    ensure!(list(name.clone()).await?[0].enabled);
    // The same package in another project stays off; it is addressed by id too.
    let projects = app.snapshot().await?.projects;
    let second_id = projects
        .iter()
        .find(|project| project.name == other)
        .context("second project")?
        .id
        .to_string();
    ensure!(!list(second_id).await?[0].enabled);

    app.cli(&["skills", "disable", "notes", "--project", &name])
        .await?;
    ensure!(!list(name.clone()).await?[0].enabled);
    // A name that is not exactly one project's is refused.
    app.cli(&["project", &name, &second.path().display().to_string()])
        .await?;
    let ambiguous = capture(app.command(&["skills", "list", "--project", &name])).await?;
    ensure!(!ambiguous.status.success());
    ensure!(String::from_utf8(ambiguous.stderr)?.contains("several projects"));
    let missing = capture(app.command(&["skills", "list", "--project", "no such project"])).await?;
    ensure!(!missing.status.success());
    app.shutdown().await
}

#[tokio::test]
async fn status_reports_build_id_and_graceful_restart_and_cancel_work_over_cli() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    let status_toml = app.cli(&["status"]).await?;
    let status: toml::Value = toml::from_str(&status_toml)?;
    ensure!(
        status.get("client_build").and_then(|v| v.as_str()) == Some(a206_core::BUILD_ID),
        "{status_toml}"
    );
    ensure!(
        status.get("gateway_outdated").and_then(|v| v.as_bool()) == Some(false),
        "{status_toml}"
    );
    let info = status
        .get("gateway")
        .and_then(|g| g.get("info"))
        .context("gateway info")?;
    let initial_pid = info
        .get("pid")
        .and_then(|v| v.as_integer())
        .context("initial pid")?;
    ensure!(
        info.get("build").and_then(|v| v.as_str()) == Some(a206_core::BUILD_ID),
        "{status_toml}"
    );

    // Drain directly via socket, verify new work is rejected, then cancel-restart via CLI.
    let drained = socket_request(&app, uuid::Uuid::new_v4(), Command::Drain).await?;
    ensure!(drained == Reply::Ok, "{drained:?}");
    let blocked = socket_request(
        &app,
        uuid::Uuid::new_v4(),
        Command::CreateThread {
            title: "Blocked".into(),
            mode: a206_core::Mode::Chat,
        },
    )
    .await?;
    ensure!(
        matches!(blocked, Reply::Error(ref e) if e.kind == a206_core::ErrorKind::Unavailable),
        "{blocked:?}"
    );

    let resumed: GatewayReport = toml::from_str(&app.cli(&["gateway", "cancel-restart"]).await?)?;
    ensure!(resumed.phase == GatewayPhase::Running);
    ensure!(!resumed.pending_restart);
    ensure!(
        resumed.info.as_ref().and_then(|i| i.accepting_work) == Some(true),
        "{resumed:?}"
    );

    // Graceful restart when idle restarts immediately into a new process.
    let restarted = report(&app, "restart").await?;
    ensure!(restarted.phase == GatewayPhase::Running);
    let new_pid = i64::from(restarted.info.as_ref().context("new info")?.pid);
    ensure!(new_pid != initial_pid, "expected a new gateway process");

    app.shutdown().await
}
