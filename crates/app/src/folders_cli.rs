//! `agent206 folders`: the folders agents may use outside a project
//! (FILE-030, FILE-031), and granting or revoking one.
use a206_core::{
    Command, Reply, Snapshot,
    folders::{FolderGrant, FolderGrantDraft, FolderHolder},
};
use a206_runtime::client::Client;
use anyhow::{Result, bail};
use clap::{Args, Subcommand};

#[derive(Debug, Subcommand)]
pub enum FoldersAction {
    /// Let agents use a folder outside a project.
    Grant(GrantFolder),
    /// Withdraw a folder grant, by the ID the listing shows.
    Revoke { id: uuid::Uuid },
}

#[derive(Debug, Args)]
pub struct GrantFolder {
    /// The folder: an absolute path or one starting with `~/`. Not the home
    /// folder itself, Agent 206's own data or a credentials folder.
    path: std::path::PathBuf,
    /// Also allow creating, changing and deleting files there.
    #[arg(long)]
    write: bool,
    /// Grant it to this agent's conversations instead of your own
    /// conversations that no agent carries.
    #[arg(long, conflicts_with = "conversation")]
    agent: Option<String>,
    /// Grant it to this one conversation only.
    #[arg(long)]
    conversation: Option<uuid::Uuid>,
    /// How long it lasts, in minutes (1 to 43200); until revoked if absent.
    #[arg(long)]
    minutes: Option<u64>,
}

/// `agent206 folders` lists; the actions change one grant.
pub async fn run(client: &Client, action: Option<FoldersAction>) -> Result<()> {
    match action {
        None => {
            let snapshot = snapshot(client).await?;
            print!("{}", render(&snapshot)?);
            Ok(())
        }
        Some(FoldersAction::Grant(options)) => {
            let holder = match (options.agent, options.conversation) {
                (Some(id), _) => FolderHolder::Agent { id },
                (None, Some(id)) => FolderHolder::Conversation { id },
                (None, None) => FolderHolder::Conversations,
            };
            let grant = FolderGrantDraft {
                path: options.path,
                write: options.write,
                holder,
                seconds: options.minutes.map(|minutes| minutes.saturating_mul(60)),
            };
            ok(client.call(Command::GrantFolder { grant }).await?)
        }
        Some(FoldersAction::Revoke { id }) => ok(client.call(Command::RevokeFolder { id }).await?),
    }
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

/// The grants as TOML.
fn render(snapshot: &Snapshot) -> Result<String> {
    #[derive(serde::Serialize)]
    struct Listing<'a> {
        folders: &'a [FolderGrant],
    }
    Ok(toml::to_string(&Listing {
        folders: &snapshot.settings.folder_grants,
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listing_names_each_folder_and_its_holder() {
        let mut snapshot = a206_core::Snapshot {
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
        };
        let id = uuid::Uuid::new_v4();
        snapshot.settings.folder_grants = vec![FolderGrant {
            id,
            path: "/srv/reports".into(),
            write: true,
            holder: FolderHolder::Agent { id: "clerk".into() },
            expires_at: None,
            reason: None,
            granted_at: 0,
        }];
        let text = render(&snapshot).unwrap();
        assert!(
            text.contains("/srv/reports") && text.contains("clerk"),
            "{text}"
        );
        assert!(text.contains(&id.to_string()), "{text}");
    }
}
