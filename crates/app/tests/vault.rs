#![cfg(unix)]
//! The real CLI starts a separate broker process, reports honest locked state
//! without prompting, and stops the broker on request.
#[allow(dead_code)]
mod support;
use anyhow::Result;
use support::{binary, capture};
use tokio::process::Command;

fn vault(root: &std::path::Path, args: &[&str]) -> Result<Command> {
    let mut command = Command::new(binary()?);
    command.arg("--data-dir").arg(root).arg("vault").args(args);
    Ok(command)
}

#[tokio::test]
async fn broker_autostarts_reports_locked_state_and_stops() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let status = capture(vault(root, &["status"])?).await?;
    assert!(status.status.success(), "{status:?}");
    let text = String::from_utf8(status.stdout)?;
    assert!(text.contains("exists\tno") && text.contains("unlocked\tno"));
    assert!(text.contains("two-factor\tunknown while locked"));
    let socket = root.join("vault").join("broker.sock");
    assert!(socket.exists());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(root.join("vault"))?.permissions().mode() & 0o777,
        0o700
    );
    // Locked: listing fails with an explanation instead of returning nothing.
    let list = capture(vault(root, &["list"])?).await?;
    assert!(!list.status.success());
    assert!(String::from_utf8(list.stderr)?.contains("locked"));
    let stop = capture(vault(root, &["stop"])?).await?;
    assert!(stop.status.success(), "{stop:?}");
    for _ in 0..100 {
        if !socket.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!socket.exists());
    // Stopping again reports the absence and starts nothing.
    let again = capture(vault(root, &["stop"])?).await?;
    assert!(again.status.success(), "{again:?}");
    assert!(String::from_utf8(again.stdout)?.contains("not running"));
    assert!(!socket.exists());
    Ok(())
}

#[tokio::test]
async fn vault_import_preview_never_copies_unlocks_or_starts_a_gateway() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("target");
    std::fs::create_dir(&root)?;
    std::fs::write(root.join("gateway.stopped"), "deliberately stopped")?;
    let source = directory.path().join("source/secrets.json");
    let password = uuid::Uuid::new_v4().to_string();
    let mut original = a206_vault::Vault::locked(source.clone());
    original.unlock(&a206_vault::Secret::new(password.clone()))?;
    original.lock();
    let before = std::fs::read(&source)?;
    // Explicitly owned process; failed assertions kill it on drop. A successful
    // run requests shutdown and awaits it before dropping the private profile.
    let mut broker = vault(&root, &["broker"])?
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(support::TIMEOUT, async {
        loop {
            match a206_broker::Client::connect(&root, a206_broker::Role::User).await {
                Ok(_) => break,
                Err(a206_broker::ClientError::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    tokio::task::yield_now().await
                }
                Err(error) => panic!("test broker failed: {error:?}"),
            }
        }
    })
    .await?;
    let mut command = vault(&root, &["import"])?;
    command.arg(&source);
    let output = capture(command).await?;
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout)?;
    assert!(text.contains("SHA-256") && text.contains("Not imported"));
    assert!(!text.contains(&password));
    assert_eq!(std::fs::read(&source)?, before);
    assert!(!a206_broker::vault_path(&root).exists());
    assert!(!root.join("gateway.sock").exists());
    assert!(root.join("gateway.stopped").exists());
    let stop = capture(vault(&root, &["stop"])?).await?;
    assert!(stop.status.success(), "{stop:?}");
    assert!(
        tokio::time::timeout(support::TIMEOUT, broker.wait())
            .await??
            .success()
    );
    Ok(())
}

/// ENV-001, ENV-012, ENV-024: the real main broker starts an environment's
/// broker as its own process, with the key on its pipe; the environment's
/// vault opens on its own socket, and locking it ends that process.
#[tokio::test]
async fn environment_brokers_run_as_their_own_processes() -> Result<()> {
    use a206_broker::{Client, Reply, Request, Role, WireSecret, environment_root};
    let directory = tempfile::tempdir()?;
    let root = directory.path().to_owned();
    let mut broker = vault(&root, &["broker"])?
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut user = tokio::time::timeout(support::TIMEOUT, async {
        loop {
            if let Ok(client) = Client::connect(&root, Role::User).await {
                break client;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    user.call(Request::Unlock {
        password: WireSecret::new(uuid::Uuid::new_v4().to_string()),
        totp: None,
        create: true,
    })
    .await?;
    let Reply::Environment(record) = user
        .call(Request::CreateEnvironment {
            draft: a206_vault::EnvironmentDraft::new("Sealed", "lock", "violet"),
        })
        .await?
    else {
        anyhow::bail!("unexpected reply");
    };
    let Reply::EnvironmentPairing { .. } = user
        .call(Request::UnlockEnvironment { id: record.id })
        .await?
    else {
        anyhow::bail!("unexpected reply");
    };
    let inner = environment_root(&root, record.id);
    let mut inside = Client::connect(&inner, Role::User).await?;
    let Reply::Status(status) = inside.call(Request::Status).await? else {
        anyhow::bail!("unexpected reply");
    };
    assert!(status.unlocked);
    // Its broker is another process than the main one.
    let socket = inner.join("vault").join("broker.sock");
    assert!(socket.exists());
    user.call(Request::LockEnvironment { id: record.id })
        .await?;
    tokio::time::timeout(support::TIMEOUT, async {
        while socket.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    user.call(Request::Shutdown).await?;
    tokio::time::timeout(support::TIMEOUT, broker.wait()).await??;
    Ok(())
}

/// ENV-003, ENV-013, ENV-022: a sealed gateway takes its store key from its
/// environment's broker, keeps its state encrypted, and stops when the
/// environment locks.
#[tokio::test]
async fn a_sealed_gateway_encrypts_its_state_and_stops_on_lock() -> Result<()> {
    use a206_broker::{Client, Reply, Request, Role, WireSecret, environment_root};
    use tokio::io::AsyncWriteExt;
    let directory = tempfile::tempdir()?;
    let root = directory.path().to_owned();
    let mut broker = vault(&root, &["broker"])?
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut user = tokio::time::timeout(support::TIMEOUT, async {
        loop {
            if let Ok(client) = Client::connect(&root, Role::User).await {
                break client;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    user.call(Request::Unlock {
        password: WireSecret::new(uuid::Uuid::new_v4().to_string()),
        totp: None,
        create: true,
    })
    .await?;
    let Reply::Environment(record) = user
        .call(Request::CreateEnvironment {
            draft: a206_vault::EnvironmentDraft::new("Sealed", "lock", "violet"),
        })
        .await?
    else {
        anyhow::bail!("unexpected reply");
    };
    let Reply::EnvironmentPairing { token } = user
        .call(Request::UnlockEnvironment { id: record.id })
        .await?
    else {
        anyhow::bail!("unexpected reply");
    };
    let inner = environment_root(&root, record.id);
    let mut gateway = Command::new(support::binary()?)
        .arg("--data-dir")
        .arg(&inner)
        .args(["gateway", "--daemon", "--sealed"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = gateway.stdin.take().expect("piped");
    stdin
        .write_all(format!("{}\n", token.expose()).as_bytes())
        .await?;
    drop(stdin);
    let socket = inner.join("gateway.sock");
    tokio::time::timeout(support::TIMEOUT, async {
        while tokio::net::UnixStream::connect(&socket).await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    // Unlocking again replaces the environment's pairing; the running
    // gateway takes the new one and the broker accepts it from it.
    let Reply::EnvironmentPairing { token: again } = user
        .call(Request::UnlockEnvironment { id: record.id })
        .await?
    else {
        anyhow::bail!("unexpected reply");
    };
    assert_ne!(again.expose(), token.expose());
    a206_runtime::vault::pair_running_gateway(&inner, again.expose()).await?;
    // Its state is encrypted: no SQLite header, no readable schema.
    let state = std::fs::read(inner.join("state.sqlite3"))?;
    assert!(!state.is_empty());
    assert!(!state.starts_with(b"SQLite format 3"));
    assert!(!state.windows(8).any(|w| w == b"snapshot"));
    // Locking the environment stops its gateway.
    user.call(Request::LockEnvironment { id: record.id })
        .await?;
    tokio::time::timeout(support::TIMEOUT, gateway.wait()).await??;
    assert!(tokio::net::UnixStream::connect(&socket).await.is_err());
    user.call(Request::Shutdown).await?;
    tokio::time::timeout(support::TIMEOUT, broker.wait()).await??;
    Ok(())
}

/// `vault --environment` never opens, pairs or starts an environment's
/// vault itself: those go through `agent206 environments`.
#[tokio::test]
async fn vault_commands_inside_an_environment_never_open_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for action in ["init", "unlock", "pair", "stop"] {
        let mut command = Command::new(binary()?);
        command
            .arg("--data-dir")
            .arg(root)
            .args(["vault", "--environment", "Sealed", action]);
        let out = capture(command).await?;
        assert!(!out.status.success(), "{action}: {out:?}");
        let text = String::from_utf8(out.stderr)?;
        assert!(
            text.contains("only through `agent206 environments`"),
            "{text}"
        );
    }
    // Nothing was started.
    assert!(!root.join("vault").join("broker.sock").exists());
    Ok(())
}
