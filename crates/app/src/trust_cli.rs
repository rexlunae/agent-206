//! `agent206 trust`: inspect and manage Workspace Trust (Restricted Mode)
//! through the gateway's [`Command::SetWorkspaceTrust`] API (AUTH-039, D-31).
use a206_core::{Command, Project, Reply, Snapshot, trust::is_project_trusted};
use a206_runtime::client::Client;
use anyhow::{Result, bail};
use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum TrustAction {
    /// List known projects and workspace trust records as TOML.
    List,
    /// Explicitly trust a project (by ID or exact name) or directory path.
    Allow {
        /// Project ID, exact project name, or directory path.
        target: String,
        /// Optional note recorded alongside the trust decision.
        #[arg(long)]
        note: Option<String>,
    },
    /// Return a project (by ID or exact name) or directory path to Restricted Mode.
    Restrict {
        /// Project ID, exact project name, or directory path.
        target: String,
        /// Optional note recorded alongside the restriction.
        #[arg(long)]
        note: Option<String>,
    },
}

/// `agent206 trust` (or `trust list`) prints status; `allow` / `restrict`
/// update trust through [`Command::SetWorkspaceTrust`].
pub async fn run(client: &Client, action: Option<TrustAction>) -> Result<()> {
    match action {
        None | Some(TrustAction::List) => {
            let snapshot = snapshot(client).await?;
            print!("{}", render(&snapshot)?);
            Ok(())
        }
        Some(TrustAction::Allow { target, note }) => set_trust(client, &target, true, note).await,
        Some(TrustAction::Restrict { target, note }) => {
            set_trust(client, &target, false, note).await
        }
    }
}

async fn set_trust(
    client: &Client,
    target: &str,
    trusted: bool,
    note: Option<String>,
) -> Result<()> {
    let snapshot = snapshot(client).await?;
    let path = resolve_target(&snapshot.projects, target)?;
    ok(client
        .call(Command::SetWorkspaceTrust {
            path,
            trusted,
            note,
        })
        .await?)?;
    println!("OK");
    Ok(())
}

async fn snapshot(client: &Client) -> Result<Box<Snapshot>> {
    match client.call(Command::Snapshot).await? {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("gateway did not send a snapshot"),
    }
}

fn ok(reply: Reply) -> Result<()> {
    match reply {
        Reply::Ok => Ok(()),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("unexpected gateway reply"),
    }
}

/// Resolve `<project-or-path>` to a path string for [`Command::SetWorkspaceTrust`].
///
/// An existing project ID or unique exact project name resolves to that
/// project's canonical root path; any other value is passed as a directory
/// path (relative paths without a leading `~` are resolved against the current
/// working directory).
pub(crate) fn resolve_target(projects: &[Project], target: &str) -> Result<String> {
    if target.trim().is_empty() {
        bail!("workspace path is required");
    }
    if let Ok(id) = target.parse::<uuid::Uuid>()
        && let Some(project) = projects.iter().find(|p| p.id == id)
    {
        return Ok(project.root.clone());
    }
    let named: Vec<_> = projects.iter().filter(|p| p.name == target).collect();
    match named.as_slice() {
        [one] => return Ok(one.root.clone()),
        [_, ..] => bail!("multiple projects are named \"{target}\"; pass the project id or path"),
        [] => {}
    }
    let path = std::path::Path::new(target);
    if path.is_absolute() || target == "~" || target.starts_with("~/") {
        return Ok(target.to_owned());
    }
    let cwd = std::env::current_dir()?;
    let joined = cwd.join(path);
    joined.to_str().map(str::to_owned).ok_or_else(|| {
        anyhow::anyhow!(
            "{} is not UTF-8; workspace paths must be UTF-8",
            joined.display()
        )
    })
}

/// Render workspace trust status as TOML.
pub(crate) fn render(snapshot: &Snapshot) -> Result<String> {
    #[derive(serde::Serialize)]
    struct ProjectTrust<'a> {
        id: uuid::Uuid,
        name: &'a str,
        root: &'a str,
        trusted: bool,
    }
    #[derive(serde::Serialize)]
    struct LedgerEntry<'a> {
        path: &'a str,
        trusted: bool,
        updated_at_ms: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<&'a str>,
    }
    #[derive(serde::Serialize)]
    struct Listing<'a> {
        projects: Vec<ProjectTrust<'a>>,
        workspaces: Vec<LedgerEntry<'a>>,
    }
    let ledger = &snapshot.settings.trusted_workspaces;
    let projects = snapshot
        .projects
        .iter()
        .map(|project| ProjectTrust {
            id: project.id,
            name: &project.name,
            root: &project.root,
            trusted: is_project_trusted(ledger, project),
        })
        .collect();
    let workspaces = ledger
        .iter()
        .map(|(path, record)| LedgerEntry {
            path,
            trusted: record.trusted,
            updated_at_ms: record.updated_at_ms,
            note: record.note.as_deref(),
        })
        .collect();
    Ok(toml::to_string_pretty(&Listing {
        projects,
        workspaces,
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{Id, WorkspaceTrustRecord};

    fn sample_snapshot() -> Snapshot {
        Snapshot {
            settings: Default::default(),
            threads: vec![],
            projects: vec![],
            catalogs: vec![],
            downloads: vec![],
            plugins: vec![],
            messengers: vec![],
            last_event: 0,
            managed_joshua_provider: None,
            joshua_instances: vec![],
            mcp_servers: vec![],
            jobs: vec![],
            extension_proposals: vec![],
            goals: vec![],
            work_items: vec![],
            staffing: vec![],
        }
    }

    #[test]
    fn resolve_target_handles_project_id_unique_name_ambiguity_and_paths() {
        let first = Project {
            id: Id::new_v4(),
            name: "alpha".into(),
            root: "/srv/code/alpha".into(),
            manager: Id::new_v4(),
        };
        let dup_a = Project {
            id: Id::new_v4(),
            name: "dup".into(),
            root: "/srv/code/dup-a".into(),
            manager: Id::new_v4(),
        };
        let dup_b = Project {
            id: Id::new_v4(),
            name: "dup".into(),
            root: "/srv/code/dup-b".into(),
            manager: Id::new_v4(),
        };
        let projects = [first.clone(), dup_a, dup_b];

        assert_eq!(
            resolve_target(&projects, &first.id.to_string()).unwrap(),
            "/srv/code/alpha"
        );
        assert_eq!(
            resolve_target(&projects, "alpha").unwrap(),
            "/srv/code/alpha"
        );
        assert!(resolve_target(&projects, "dup").is_err());
        assert_eq!(
            resolve_target(&projects, "/tmp/other").unwrap(),
            "/tmp/other"
        );
        assert_eq!(resolve_target(&projects, "~/repo").unwrap(), "~/repo");
    }

    #[test]
    fn resolve_target_refuses_an_empty_target_instead_of_using_the_current_directory() {
        for target in ["", "   ", "\t\n"] {
            let error = resolve_target(&[], target).unwrap_err();
            assert_eq!(error.to_string(), "workspace path is required");
        }
    }

    #[test]
    fn render_lists_projects_and_workspace_ledger_as_toml() {
        let mut snapshot = sample_snapshot();
        let trusted_project = Project {
            id: Id::new_v4(),
            name: "trusted-app".into(),
            root: "/srv/trusted".into(),
            manager: Id::new_v4(),
        };
        let restricted_project = Project {
            id: Id::new_v4(),
            name: "untrusted-repo".into(),
            root: "/srv/untrusted".into(),
            manager: Id::new_v4(),
        };
        snapshot.projects = vec![trusted_project, restricted_project];
        snapshot.settings.trusted_workspaces.insert(
            "/srv/trusted".into(),
            WorkspaceTrustRecord {
                trusted: true,
                updated_at_ms: 1_700_000_000_000,
                note: Some("audited".into()),
            },
        );
        let text = render(&snapshot).unwrap();
        let parsed: toml::Value = toml::from_str(&text).unwrap();
        let projects = parsed["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 2);
        assert_eq!(projects[0]["name"].as_str(), Some("trusted-app"));
        assert_eq!(projects[0]["trusted"].as_bool(), Some(true));
        assert_eq!(projects[1]["name"].as_str(), Some("untrusted-repo"));
        assert_eq!(projects[1]["trusted"].as_bool(), Some(false));

        let workspaces = parsed["workspaces"].as_array().unwrap();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0]["path"].as_str(), Some("/srv/trusted"));
        assert_eq!(workspaces[0]["note"].as_str(), Some("audited"));
    }
}
