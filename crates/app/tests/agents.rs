//! `agent206 agents` and `agent206 staffing` against a real gateway.
#![cfg(unix)]
#![forbid(unsafe_code)]
mod support;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use support::{App, capture, capture_input};

/// Run `args` with `input` on stdin.
async fn with_input(app: &App, args: &[&str], input: &str) -> Result<std::process::Output> {
    capture_input(app.command(args), Some(input.as_bytes())).await
}

fn digest(stderr: &[u8]) -> Result<String> {
    let text = String::from_utf8(stderr.to_vec())?;
    text.strip_prefix("digest ")
        .and_then(|rest| rest.split(';').next())
        .map(str::to_owned)
        .with_context(|| format!("no digest in {text:?}"))
}

#[tokio::test]
async fn agents_are_created_edited_staffed_started_and_deleted() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    let root = tempfile::tempdir()?;
    let project = format!("agents-{}", uuid::Uuid::new_v4().simple());
    app.cli(&["project", &project, &root.path().display().to_string()])
        .await?;
    let name = format!("Coder-{}", uuid::Uuid::new_v4().simple());
    let file = format!("name = \"{name}\"\nrole = \"Writes code.\"\nfunction = \"code\"\n");
    support::checked(
        with_input(&app, &["agents", "create", "coder", "--file", "-"], &file).await?,
    )?;
    // A second create of the same ID is refused rather than replacing it.
    ensure!(
        !with_input(&app, &["agents", "create", "coder", "--file", "-"], &file)
            .await?
            .status
            .success()
    );
    let listed: toml::Table = toml::from_str(&app.cli(&["agents"]).await?)?;
    ensure!(
        listed["agents"][0]["name"].as_str() == Some(name.as_str()),
        "{listed}"
    );

    let shown = capture(app.command(&["agents", "show", "coder"])).await?;
    ensure!(shown.status.success());
    let opened = digest(&shown.stderr)?;
    let text = String::from_utf8(shown.stdout)?;
    ensure!(text.contains(&name), "{text}");

    // An edit from a file names the version it was made from.
    let renamed = format!("Coder-{}", uuid::Uuid::new_v4().simple());
    let edited = text.replace(&name, &renamed);
    support::checked(
        with_input(
            &app,
            &[
                "agents", "edit", "coder", "--file", "-", "--digest", &opened,
            ],
            &edited,
        )
        .await?,
    )?;
    // The same digest again is stale now: a conflict, not an overwrite.
    let stale = with_input(
        &app,
        &[
            "agents", "edit", "coder", "--file", "-", "--digest", &opened,
        ],
        &text,
    )
    .await?;
    ensure!(!stale.status.success());
    ensure!(
        String::from_utf8(stale.stderr)?.contains("changed"),
        "a stale edit names the conflict"
    );

    // An edit in the editor; `cp FILE` stands in for one, writing FILE over
    // the text it opens.
    let third = format!("Coder-{}", uuid::Uuid::new_v4().simple());
    let scratch = tempfile::tempdir()?;
    let prepared = scratch.path().join("prepared.toml");
    // An editor whose path has a space, quoted as a user would.
    let spaced = scratch.path().join("my editor");
    std::fs::create_dir(&spaced)?;
    let cp = spaced.join("cp");
    std::fs::copy("/bin/cp", &cp)?;
    let edit_with = |text: String| {
        std::fs::write(&prepared, text)?;
        let mut command = app.command(&["agents", "edit", "coder"]);
        command
            .env_remove("VISUAL")
            .env(
                "EDITOR",
                format!("'{}' '{}'", cp.display(), prepared.display()),
            )
            .env("TMPDIR", scratch.path());
        Ok::<_, anyhow::Error>(capture(command))
    };
    let kept = || -> Result<usize> {
        Ok(std::fs::read_dir(scratch.path())?
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("agent206-agent-")
            })
            .count())
    };
    support::checked(edit_with(text.replace(&name, &third))?.await?)?;
    let shown = capture(app.command(&["agents", "show", "coder"])).await?;
    ensure!(String::from_utf8(shown.stdout)?.contains(&third));
    // An editor that changes nothing saves nothing.
    let mut unchanged = app.command(&["agents", "edit", "coder"]);
    unchanged.env_remove("VISUAL").env("EDITOR", "true");
    let output = capture(unchanged).await?;
    ensure!(output.status.success());
    ensure!(String::from_utf8(output.stderr)?.contains("no changes"));
    // An edit that does not parse is kept, and nothing is saved.
    let output = edit_with(text.replace("name =", "nom ="))?.await?;
    ensure!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(stderr.contains("your edit is in"), "{stderr}");
    ensure!(stderr.contains("nothing was sent"), "{stderr}");
    ensure!(kept()? == 1, "the broken edit is kept");
    let shown = capture(app.command(&["agents", "show", "coder"])).await?;
    ensure!(String::from_utf8(shown.stdout)?.contains(&third));

    // Staffing: within the agent's ceiling, listed with its project.
    let staff = |extra: &[&str]| {
        let mut args = vec!["staffing", "set", "coder", "--project", project.as_str()];
        args.extend_from_slice(extra);
        capture(app.command(&args))
    };
    let above = staff(&["--allow", "browser"]).await?;
    ensure!(!above.status.success(), "Code agents never browse");
    support::checked(staff(&["--allow", "read_workspace", "--tool", "edit_file=ask"]).await?)?;
    let listed: toml::Table =
        toml::from_str(&app.cli(&["staffing", "--project", &project]).await?)?;
    let record = &listed["staffing"][0];
    ensure!(record["agent"].as_str() == Some("coder"), "{listed}");
    ensure!(record["project_name"].as_str() == Some(project.as_str()));
    ensure!(
        record["default"].as_bool() == Some(true),
        "first is the default"
    );
    ensure!(record["tool_permissions"]["edit_file"].as_str() == Some("ask"));
    support::checked(staff(&["--rounds", "3"]).await?)?;
    // An edit the gateway refuses, narrowing below a grant, is kept too.
    let current = String::from_utf8(
        capture(app.command(&["agents", "show", "coder"]))
            .await?
            .stdout,
    )?;
    let output = edit_with(format!("{current}capabilities = []\n"))?.await?;
    ensure!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(stderr.contains("your edit is in"), "{stderr}");
    // Sent, so the save is not called undone: the user is shown where to look.
    ensure!(stderr.contains("agents show coder"), "{stderr}");
    ensure!(kept()? == 2, "the refused edit is kept");
    let listed: toml::Table = toml::from_str(&app.cli(&["staffing"]).await?)?;
    let record = &listed["staffing"][0];
    ensure!(record["budget"]["rounds"].as_integer() == Some(3));
    ensure!(
        record["capabilities"][0].as_str() == Some("read_workspace"),
        "a change keeps the grant it does not name: {listed}"
    );

    // A disabled agent starts nothing; enabled again, it does.
    app.cli(&["agents", "disable", "coder"]).await?;
    let listed: toml::Table = toml::from_str(&app.cli(&["agents"]).await?)?;
    ensure!(listed["agents"][0]["disabled"].as_bool() == Some(true));
    let start = [
        "agents",
        "start",
        "coder",
        "--project",
        &project,
        "--title",
        "Fix it",
    ];
    ensure!(!capture(app.command(&start)).await?.status.success());
    app.cli(&["agents", "enable", "coder"]).await?;
    let thread: uuid::Uuid = app.cli(&start).await?.trim().parse()?;
    let snapshot = app.snapshot().await?;
    let started = snapshot
        .threads
        .iter()
        .find(|t| t.id == thread)
        .context("started conversation")?;
    ensure!(started.agent.as_ref().is_some_and(|a| a.id == "coder"));

    // Deleting is refused while staffed and with a stale digest.
    let current = digest(
        &capture(app.command(&["agents", "show", "coder"]))
            .await?
            .stderr,
    )?;
    let delete = ["agents", "delete", "coder", "--digest", &current];
    ensure!(!capture(app.command(&delete)).await?.status.success());
    app.cli(&["staffing", "remove", "coder", "--project", &project])
        .await?;
    let stale = ["agents", "delete", "coder", "--digest", &opened];
    ensure!(!capture(app.command(&stale)).await?.status.success());
    app.cli(&delete).await?;
    let listed: toml::Table = toml::from_str(&app.cli(&["agents"]).await?)?;
    ensure!(
        listed
            .get("agents")
            .and_then(|a| a.as_array())
            .is_none_or(|a| a.is_empty()),
        "{listed}"
    );
    app.shutdown().await
}

#[tokio::test]
async fn a_projects_soul_becomes_its_default_agents_personality_only_when_accepted() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    let root = tempfile::tempdir()?;
    let project = format!("soul-{}", uuid::Uuid::new_v4().simple());
    app.cli(&["project", &project, &root.path().display().to_string()])
        .await?;
    let personality = ["agents", "personality", "--project", project.as_str()];
    // No default agent yet.
    let output = capture(app.command(&personality)).await?;
    ensure!(!output.status.success());
    ensure!(String::from_utf8(output.stderr)?.contains("default agent"));

    let file = "name = \"Helper\"\nrole = \"Helps.\"\nfunction = \"chat\"\n";
    support::checked(
        with_input(&app, &["agents", "create", "helper", "--file", "-"], file).await?,
    )?;
    app.cli(&["staffing", "set", "helper", "--project", &project])
        .await?;
    // No SOUL.md or IDENTITY.md to offer.
    ensure!(!capture(app.command(&personality)).await?.status.success());
    let (soul, identity) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    std::fs::write(root.path().join("SOUL.md"), soul.to_string())?;
    std::fs::write(root.path().join("IDENTITY.md"), identity.to_string())?;

    // Declined, and with stdin closed: nothing changes.
    for answer in [Some("n\n"), None] {
        let output = capture_input(app.command(&personality), answer.map(str::as_bytes)).await?;
        let shown = support::checked(output)?;
        ensure!(shown.contains(&soul.to_string()) && shown.contains(&identity.to_string()));
        ensure!(shown.contains("SOUL.md and IDENTITY.md"), "{shown}");
        let current = app.cli(&["agents", "show", "helper"]).await?;
        ensure!(!current.contains("personality"), "{current}");
    }
    support::checked(with_input(&app, &personality, "y\n").await?)?;
    let current = app.cli(&["agents", "show", "helper"]).await?;
    let saved: toml::Table = toml::from_str(&current)?;
    ensure!(
        saved["personality"].as_str() == Some(format!("{soul}\n\n{identity}").as_str()),
        "{current}"
    );
    app.shutdown().await
}

#[tokio::test]
async fn a_rustyclaw_soul_is_offered_to_a_projects_default_agent_on_import() -> Result<()> {
    let mut app = App::start(tempfile::tempdir()?, BTreeMap::new()).await?;
    let root = tempfile::tempdir()?;
    let project = format!("claw-{}", uuid::Uuid::new_v4().simple());
    app.cli(&["project", &project, &root.path().display().to_string()])
        .await?;
    let file = "name = \"Helper\"\nrole = \"Helps.\"\nfunction = \"chat\"\n";
    support::checked(
        with_input(&app, &["agents", "create", "helper", "--file", "-"], file).await?,
    )?;
    app.cli(&["staffing", "set", "helper", "--project", &project])
        .await?;
    let source = tempfile::tempdir()?;
    let workspace = source.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    // A custom provider the import would add, so that importing before
    // the refusal below would show.
    let provider = format!("claw-{}", uuid::Uuid::new_v4().simple());
    std::fs::write(
        source.path().join("config.toml"),
        format!(
            "[[custom_providers]]\nid = \"{provider}\"\nbase_url = \"https://models.example.test/v1\"\n"
        ),
    )?;
    let (soul, identity) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    std::fs::write(workspace.join("SOUL.md"), format!("\n{soul}\n"))?;
    std::fs::write(workspace.join("IDENTITY.md"), identity.to_string())?;
    let source = source.path().display().to_string();

    // The preview names the files and says they are not instructions.
    let preview = app.cli(&["import", "rustyclaw", &source]).await?;
    ensure!(preview.contains("personality from"), "{preview}");
    ensure!(!preview.contains("workspace instructions"), "{preview}");
    // Offering it needs --apply.
    let unapplied = [
        "import",
        "rustyclaw",
        &source,
        "--personality-project",
        &project,
    ];
    ensure!(!capture(app.command(&unapplied)).await?.status.success());
    // Nor is it offered with --toml, whose output may be kept in a file.
    let as_toml = [
        "import",
        "rustyclaw",
        &source,
        "--apply",
        "--skip-vault",
        "--toml",
        "--personality-project",
        &project,
    ];
    let output = capture(app.command(&as_toml)).await?;
    ensure!(!output.status.success());
    ensure!(!String::from_utf8(output.stdout)?.contains(&soul.to_string()));
    ensure!(!app.root.join("imports").exists());

    // A project with no default agent is refused before anything is imported.
    let elsewhere = format!("none-{}", uuid::Uuid::new_v4().simple());
    let other = tempfile::tempdir()?;
    app.cli(&["project", &elsewhere, &other.path().display().to_string()])
        .await?;
    let refused = [
        "import",
        "rustyclaw",
        &source,
        "--apply",
        "--skip-vault",
        "--personality-project",
        &elsewhere,
    ];
    let output = capture(app.command(&refused)).await?;
    ensure!(!output.status.success());
    ensure!(String::from_utf8(output.stderr)?.contains("default agent"));
    ensure!(!app.root.join("imports").exists());
    let snapshot = app.snapshot().await?;
    ensure!(
        !snapshot
            .settings
            .providers
            .iter()
            .any(|p| p.base_url.contains("models.example.test"))
    );

    let apply = [
        "import",
        "rustyclaw",
        &source,
        "--apply",
        "--skip-vault",
        "--personality-project",
        &project,
    ];
    for answer in [Some("n\n"), None] {
        let output = capture_input(app.command(&apply), answer.map(str::as_bytes)).await?;
        let shown = support::checked(output)?;
        ensure!(shown.contains(&soul.to_string()) && shown.contains(&identity.to_string()));
        let current = app.cli(&["agents", "show", "helper"]).await?;
        ensure!(!current.contains("personality"), "{current}");
    }
    support::checked(with_input(&app, &apply, "y\n").await?)?;
    let snapshot = app.snapshot().await?;
    ensure!(
        snapshot
            .settings
            .providers
            .iter()
            .any(|p| p.base_url.contains("models.example.test"))
    );
    let current = app.cli(&["agents", "show", "helper"]).await?;
    let saved: toml::Table = toml::from_str(&current)?;
    ensure!(
        saved["personality"].as_str() == Some(format!("{soul}\n\n{identity}").as_str()),
        "{current}"
    );
    app.shutdown().await
}
