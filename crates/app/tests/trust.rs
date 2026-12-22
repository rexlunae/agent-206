//! `agent206 trust` against a real gateway (AUTH-039).
#![cfg(unix)]
#![forbid(unsafe_code)]
mod support;
use anyhow::{Result, ensure};
use std::collections::BTreeMap;
use support::{App, capture};

#[tokio::test]
async fn auth_039_cli_trust_list_allow_restrict_and_refuse_symlink() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("repo");
    let link = parent.path().join("repo-link");
    std::fs::create_dir_all(&root)?;
    std::os::unix::fs::symlink(&root, &link)?;

    let project_name = format!("trust-{}", uuid::Uuid::new_v4().simple());
    app.cli(&["project", &project_name, &root.display().to_string()])
        .await?;

    // Newly added project starts in Restricted Mode (trusted = false).
    let listed: toml::Table = toml::from_str(&app.cli(&["trust", "list"]).await?)?;
    let project = &listed["projects"][0];
    let project_id = project["id"].as_str().expect("project id").to_owned();
    ensure!(
        project["name"].as_str() == Some(project_name.as_str()),
        "{listed}"
    );
    ensure!(project["trusted"].as_bool() == Some(false), "{listed}");

    // Trusting a symbolic link is refused by the gateway.
    let sym = capture(app.command(&["trust", "allow", &link.display().to_string()])).await?;
    ensure!(!sym.status.success(), "symlink trust must be refused");

    // Trusting by project name goes through Command::SetWorkspaceTrust.
    let allowed = app
        .cli(&["trust", "allow", &project_name, "--note", "audited"])
        .await?;
    ensure!(allowed.trim() == "OK", "{allowed:?}");
    let listed: toml::Table = toml::from_str(&app.cli(&["trust", "list"]).await?)?;
    ensure!(
        listed["projects"][0]["trusted"].as_bool() == Some(true),
        "{listed}"
    );
    ensure!(
        listed["workspaces"][0]["note"].as_str() == Some("audited"),
        "{listed}"
    );

    let snapshot = app.snapshot().await?;
    ensure!(
        snapshot
            .settings
            .trusted_workspaces
            .values()
            .any(|record| record.trusted && record.note.as_deref() == Some("audited"))
    );

    // Restricting by project ID immediately returns it to Restricted Mode.
    let restricted = app.cli(&["trust", "restrict", &project_id]).await?;
    ensure!(restricted.trim() == "OK", "{restricted:?}");
    let listed: toml::Table = toml::from_str(&app.cli(&["trust", "list"]).await?)?;
    ensure!(
        listed["projects"][0]["trusted"].as_bool() == Some(false),
        "{listed}"
    );
    ensure!(
        listed["workspaces"][0]["trusted"].as_bool() == Some(false),
        "{listed}"
    );

    app.shutdown().await
}
