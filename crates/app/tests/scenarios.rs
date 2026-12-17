//! Holdout end-to-end user-journey scenarios against the real `agent206` binary
//! and deterministic local Rust digital twins.
//!
//! Each scenario exercises a full user workflow across real processes (gateway,
//! CLI, protocol socket, and external service twin) rather than in-memory mocks.
#![cfg(unix)]
#![forbid(unsafe_code)]
mod support;

use a206_core::{
    Command as GatewayCommand, JoshuaHost, JoshuaInstanceConfig, JoshuaRunState, Mode, ModelKey,
    Reply, Role,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::Path,
    time::Duration,
};
use support::{App, TIMEOUT, capture, checked, gateway_call};
use tokio::process::Command;
use uuid::Uuid;

async fn compile_joshua_twin(directory: &Path) -> Result<()> {
    let executable = directory.join("joshua");
    let mut command = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    command
        .args(["--edition=2024", "-D", "warnings", "-o"])
        .arg(&executable)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/joshua.rs"));
    checked(capture(command).await?).context("compile Rust Joshua digital twin")?;
    Ok(())
}

fn available_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

/// Journey: dirty shell environment with ambient `JOSHUA_API_KEY` ->
/// add local Joshua -> start -> auto-registered catalog -> load model ->
/// select Joshua model in chat -> receive real streamed completion -> stop.
#[tokio::test]
async fn scenario_joshua_dirty_env_setup_to_chat() -> Result<()> {
    let directory = tempfile::Builder::new().prefix("a206-scen-").tempdir()?;
    let home = directory.path().join("home");
    let models_dir = directory.path().join("models");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&models_dir)?;

    let model_stem = format!("model-{}", Uuid::new_v4().simple());
    std::fs::write(models_dir.join(format!("{model_stem}.gguf")), b"gguf")?;

    let bin_dir = directory.path().join("bin");
    std::fs::create_dir(&bin_dir)?;
    compile_joshua_twin(&bin_dir).await?;

    let lifetime = directory.path().join("scenario-running");
    std::fs::write(&lifetime, [])?;
    let reply_nonce = format!("joshua-ok-{}", Uuid::new_v4().simple());
    let ambient_key = format!("sk-ambient-{}", Uuid::new_v4().simple());

    let mut path = vec![bin_dir];
    if let Some(current) = std::env::var_os("PATH") {
        path.extend(std::env::split_paths(&current));
    }
    let environment = BTreeMap::from([
        (OsString::from("HOME"), home.into_os_string()),
        (OsString::from("PATH"), std::env::join_paths(path)?),
        (
            OsString::from("A206_SMOKE_LIFETIME"),
            lifetime.into_os_string(),
        ),
        (
            OsString::from("A206_TWIN_REPLY"),
            OsString::from(&reply_nonce),
        ),
        // Poison the gateway environment to ensure unauthenticated managed
        // Joshua instances strip inherited JOSHUA_API_KEY instead of 401ing.
        (
            OsString::from("JOSHUA_API_KEY"),
            OsString::from(&ambient_key),
        ),
    ]);

    let mut app = App::start(directory, environment).await?;
    let port = available_port()?;
    let instance_name = format!("Local Joshua {}", Uuid::new_v4().simple());

    let Reply::JoshuaInstance(instance) = gateway_call(
        &app.root,
        GatewayCommand::SaveJoshuaInstance {
            config: JoshuaInstanceConfig {
                id: Uuid::new_v4(),
                name: instance_name.clone(),
                host: JoshuaHost::Local,
                embedded: false,
                local_port: port,
                models_dir: models_dir.to_str().context("models_dir utf8")?.to_owned(),
                options: Default::default(),
                credential: None,
                auto_register_provider: true,
                build_backends: None,
                expose: None,
            },
        },
    )
    .await?
    else {
        anyhow::bail!("expected Joshua instance reply");
    };
    let instance_id = instance.config.id;

    gateway_call(
        &app.root,
        GatewayCommand::StartJoshuaInstance { id: instance_id },
    )
    .await?;

    let snapshot = app.snapshot().await?;
    let inst = snapshot
        .joshua_instances
        .iter()
        .find(|i| i.config.name == instance_name)
        .context("Joshua instance missing from snapshot")?;
    ensure!(
        inst.run_state.is_managed_running(),
        "expected managed running Joshua, got {:?}",
        inst.run_state
    );
    let provider_id = inst
        .provider_id
        .context("auto-registered provider missing after start")?;

    let catalog = snapshot
        .catalogs
        .iter()
        .find(|c| c.provider == provider_id)
        .context("Joshua provider catalog missing after start")?;
    let default_model = catalog
        .models
        .iter()
        .find(|m| m.key.model == model_stem)
        .with_context(|| format!("discovered model {model_stem} missing from catalog"))?;
    ensure!(
        default_model.context_limit == Some(u64::from(a206_core::DEFAULT_JOSHUA_N_CTX)),
        "expected the default context window in the catalog, got {:?}",
        default_model.context_limit
    );

    // Explicitly load the model through the management API with its own context
    // window and verify both live status and the provider catalog see it.
    let load_ctx = 2048u64;
    gateway_call(
        &app.root,
        GatewayCommand::LoadJoshuaModel {
            instance_id,
            model: model_stem.clone(),
            n_ctx: Some(load_ctx as u32),
        },
    )
    .await?;
    let loaded_snapshot = app.snapshot().await?;
    let loaded_inst = loaded_snapshot
        .joshua_instances
        .iter()
        .find(|i| i.config.id == inst.config.id)
        .context("Joshua instance missing after load")?;
    ensure!(
        loaded_inst.models.iter().any(|m| {
            m.id == model_stem
                && m.loaded
                && m.n_ctx == Some(load_ctx as u32)
                && m.max_context_length.is_some()
        }),
        "expected model {model_stem} at n_ctx={load_ctx} with its trained limit: {:?}",
        loaded_inst.models
    );
    let loaded_model = loaded_snapshot
        .catalogs
        .iter()
        .find(|c| c.provider == provider_id)
        .and_then(|c| c.models.iter().find(|m| m.key.model == model_stem))
        .context("loaded Joshua model missing from provider catalog")?;
    ensure!(
        loaded_model.context_limit == Some(load_ctx),
        "expected provider catalog context_limit {load_ctx}, got {:?}",
        loaded_model.context_limit
    );

    // Create a chat conversation, select the Joshua model via the gateway
    // protocol (the same command the UI ModelSelector sends), and send a prompt.
    let Reply::Thread(thread) = toml::from_str(&app.cli(&["new", "Joshua chat"]).await?)? else {
        anyhow::bail!("expected new thread reply");
    };
    let _ = gateway_call(
        &app.root,
        GatewayCommand::ConfigureThread {
            id: thread.id,
            mode: Mode::Chat,
            model: Some(ModelKey {
                provider: provider_id,
                model: model_stem.clone(),
            }),
            subagent_models: BTreeSet::new(),
        },
    )
    .await?;

    app.cli(&["chat", &thread.id.to_string(), "Ping from scenario"])
        .await?;

    let reply_arrived = tokio::time::timeout(TIMEOUT, async {
        loop {
            let snap = app.snapshot().await?;
            if let Some(t) = snap.thread(thread.id)
                && t.messages
                    .iter()
                    .any(|m| m.role == Role::Assistant && m.text.contains(&reply_nonce))
            {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("timed out waiting for Joshua chat reply")?;
    reply_arrived?;

    gateway_call(
        &app.root,
        GatewayCommand::UnloadJoshuaModel {
            instance_id,
            model_id: model_stem.clone(),
        },
    )
    .await?;
    gateway_call(
        &app.root,
        GatewayCommand::StopJoshuaInstance { id: instance_id },
    )
    .await?;
    let stopped = app.snapshot().await?;
    let stopped_inst = stopped
        .joshua_instances
        .iter()
        .find(|i| i.config.id == inst.config.id)
        .context("Joshua instance missing after stop")?;
    ensure!(
        matches!(stopped_inst.run_state, JoshuaRunState::Stopped),
        "expected Stopped after stop, got {:?}",
        stopped_inst.run_state
    );

    app.shutdown().await
}

/// Journey: a stopped Joshua instance honestly reports Stopped and refuses
/// catalog refreshes until started, then recovers immediately on start.
#[tokio::test]
async fn scenario_stopped_joshua_reports_unavailable_until_started() -> Result<()> {
    let directory = tempfile::Builder::new().prefix("a206-scen-").tempdir()?;
    let home = directory.path().join("home");
    let models_dir = directory.path().join("models");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&models_dir)?;

    let model_stem = format!("offline-model-{}", Uuid::new_v4().simple());
    std::fs::write(models_dir.join(format!("{model_stem}.gguf")), b"gguf")?;

    let bin_dir = directory.path().join("bin");
    std::fs::create_dir(&bin_dir)?;
    compile_joshua_twin(&bin_dir).await?;

    let lifetime = directory.path().join("scenario-running");
    std::fs::write(&lifetime, [])?;

    let mut path = vec![bin_dir];
    if let Some(current) = std::env::var_os("PATH") {
        path.extend(std::env::split_paths(&current));
    }
    let environment = BTreeMap::from([
        (OsString::from("HOME"), home.into_os_string()),
        (OsString::from("PATH"), std::env::join_paths(path)?),
        (
            OsString::from("A206_SMOKE_LIFETIME"),
            lifetime.into_os_string(),
        ),
    ]);

    let mut app = App::start(directory, environment).await?;
    let port = available_port()?;
    let instance_name = format!("Stopped Joshua {}", Uuid::new_v4().simple());

    let Reply::JoshuaInstance(created) = gateway_call(
        &app.root,
        GatewayCommand::SaveJoshuaInstance {
            config: JoshuaInstanceConfig {
                id: Uuid::new_v4(),
                name: instance_name.clone(),
                host: JoshuaHost::Local,
                embedded: false,
                local_port: port,
                models_dir: models_dir.to_str().context("models_dir utf8")?.to_owned(),
                options: Default::default(),
                credential: None,
                auto_register_provider: true,
                build_backends: None,
                expose: None,
            },
        },
    )
    .await?
    else {
        anyhow::bail!("expected Joshua instance reply");
    };
    let instance_id = created.config.id;

    let before = app.snapshot().await?;
    let inst = before
        .joshua_instances
        .iter()
        .find(|i| i.config.id == instance_id)
        .context("Joshua instance missing")?;
    ensure!(
        matches!(inst.run_state, JoshuaRunState::Stopped),
        "new unstarted Joshua must be Stopped"
    );
    let provider_id = inst.provider_id.context("provider link missing")?;

    // Refreshing a stopped Joshua provider must fail honestly rather than fabricating models.
    let failed_refresh =
        capture(app.command(&["refresh-models", &provider_id.to_string()])).await?;
    ensure!(
        !failed_refresh.status.success(),
        "refresh-models unexpectedly succeeded for a stopped Joshua server"
    );

    // Once started, refreshing immediately discovers the live model catalog.
    gateway_call(
        &app.root,
        GatewayCommand::StartJoshuaInstance { id: instance_id },
    )
    .await?;
    let Reply::Catalog(catalog) = toml::from_str(
        &app.cli(&["refresh-models", &provider_id.to_string()])
            .await?,
    )?
    else {
        anyhow::bail!("expected catalog reply after start");
    };
    ensure!(
        catalog.models.iter().any(|m| m.key.model == model_stem),
        "catalog missing {model_stem} after Joshua start: {:?}",
        catalog.models
    );

    gateway_call(
        &app.root,
        GatewayCommand::StopJoshuaInstance { id: instance_id },
    )
    .await?;
    app.shutdown().await
}

/// Journey: deliberate gateway stop persists across repeated client `status`
/// polls (never auto-restarts on read-only inspection).
#[tokio::test]
async fn scenario_deliberate_gateway_stop_persists_across_status_polls() -> Result<()> {
    let directory = tempfile::Builder::new().prefix("a206-scen-").tempdir()?;
    let mut app = App::start(directory, BTreeMap::new()).await?;

    let running = app.cli(&["status"]).await?;
    ensure!(
        !running.contains("stopped") || running.contains("running"),
        "expected running gateway status, got:\n{running}"
    );

    app.shutdown().await?;

    for poll in 0..2 {
        let status_out = capture(app.command(&["status"])).await?;
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&status_out.stdout),
            String::from_utf8_lossy(&status_out.stderr)
        );
        ensure!(
            !app.root.join("gateway.sock").exists(),
            "status poll {poll} silently recreated gateway.sock after deliberate stop:\n{combined}"
        );
    }
    Ok(())
}

/// Journey: an embedded Joshua instance starts automatically alongside the
/// gateway daemon without manual `StartJoshuaInstance`, serves in-process
/// without binding `local_port`, and stops cleanly when the gateway shuts down.
#[tokio::test]
async fn scenario_embedded_joshua_starts_and_stops_with_gateway() -> Result<()> {
    let directory = tempfile::Builder::new().prefix("a206-scen-").tempdir()?;
    let models_dir = directory.path().join("models");
    std::fs::create_dir_all(&models_dir)?;
    let port = available_port()?;
    let instance_name = format!("embedded-{}", Uuid::new_v4().simple());

    let mut app = App::start(directory, BTreeMap::new()).await?;
    let Reply::JoshuaInstance(saved) = gateway_call(
        &app.root,
        GatewayCommand::SaveJoshuaInstance {
            config: JoshuaInstanceConfig {
                id: Uuid::new_v4(),
                name: instance_name.clone(),
                host: JoshuaHost::Local,
                embedded: true,
                local_port: port,
                models_dir: models_dir.to_str().context("models_dir utf8")?.to_owned(),
                options: Default::default(),
                credential: None,
                auto_register_provider: true,
                build_backends: None,
                expose: None,
            },
        },
    )
    .await?
    else {
        anyhow::bail!("expected Joshua instance reply");
    };
    let provider_id = saved
        .provider_id
        .context("auto-registered provider missing on save")?;

    // Restart the gateway daemon: the embedded instance must come up
    // automatically on boot without any manual StartJoshuaInstance call.
    app.cli(&["gateway", "restart", "--now"]).await?;

    let snapshot = app.snapshot().await?;
    let inst = snapshot
        .joshua_instances
        .iter()
        .find(|i| i.config.name == instance_name)
        .context("embedded Joshua instance missing after gateway restart")?;
    ensure!(
        inst.run_state.is_managed_running(),
        "embedded Joshua should auto-start with gateway, got {:?}",
        inst.run_state
    );

    // No internal loopback TCP socket is bound for an unexposed embedded server.
    let probe_bind = std::net::TcpListener::bind(("127.0.0.1", port));
    ensure!(
        probe_bind.is_ok(),
        "embedded Joshua should not bind loopback port {port}: {probe_bind:?}"
    );
    drop(probe_bind);

    // In-process catalog refresh works immediately after gateway boot.
    let Reply::Catalog(catalog) = toml::from_str(
        &app.cli(&["refresh-models", &provider_id.to_string()])
            .await?,
    )?
    else {
        anyhow::bail!("expected catalog reply for auto-started embedded Joshua");
    };
    ensure!(catalog.provider == provider_id);

    app.shutdown().await
}
