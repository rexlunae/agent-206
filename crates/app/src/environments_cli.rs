//! `agent206 environments`: sealed environments kept by this computer's main
//! vault (ENV-040). Every command speaks to the main vault broker; an
//! environment's key never reaches this process.
use crate::drawn::Drawn;
use crate::vault_cli::{connect, step_up};
use a206_broker::{Client, Reply, Request};
use a206_runtime::environments::{self, EnvironmentDraft, EnvironmentState, Renderer};
use anyhow::{Context as _, Result, bail};
use clap::Subcommand;
use std::path::Path;

#[derive(Subcommand)]
pub enum EnvironmentsAction {
    /// List environments by name, icon, colour, lock period and whether each
    /// is unlocked. Their content is never shown here.
    List,
    /// Create an environment (needs step-up). Its keys are made by the vault.
    Create {
        name: String,
        /// An icon name from the app's icon set.
        #[arg(long, default_value = "lock")]
        icon: String,
        /// An accent colour name from the theme.
        #[arg(long, default_value = "violet")]
        color: String,
        /// Lock after this many minutes without input, 1 to 240.
        #[arg(long, default_value_t = a206_vault::DEFAULT_LOCK_MINUTES)]
        lock_minutes: u16,
    },
    /// Change an environment's name, icon, colour or lock period.
    Change {
        name: String,
        #[arg(long)]
        rename: Option<String>,
        #[arg(long)]
        icon: Option<String>,
        #[arg(long)]
        color: Option<String>,
        #[arg(long)]
        lock_minutes: Option<u16>,
    },
    /// Unlock an environment's vault (needs step-up).
    Unlock { name: String },
    /// Open an environment in its own window. A locked one asks to be
    /// unlocked there first; its content is never read before then.
    Open {
        name: String,
        #[command(flatten)]
        drawn: Drawn,
    },
    /// Lock one environment.
    Lock { name: String },
    /// Lock every environment.
    LockAll,
    /// Delete an environment and everything in it (needs step-up). Its keys
    /// are forgotten first, so nothing left on disk can be opened again.
    Delete {
        name: String,
        /// Confirm the deletion: it cannot be undone.
        #[arg(long)]
        yes: bool,
    },
}

fn version(client: &Client) -> Result<()> {
    // Version 39 is the first that locks idle environments (ENV-021); an
    // older broker would leave one open past its lock period.
    if client.version() < a206_broker::INACTIVITY_VERSION {
        bail!(
            "the running vault broker is too old for environments; run `agent206 vault stop`, then retry"
        );
    }
    Ok(())
}

async fn list(client: &mut Client) -> Result<Vec<EnvironmentState>> {
    match client.call(Request::Environments).await? {
        Reply::Environments(list) => Ok(list),
        _ => bail!("unexpected broker reply"),
    }
}

/// The environment named `name`, compared as environment names are.
async fn find(client: &mut Client, name: &str) -> Result<EnvironmentState> {
    list(client)
        .await?
        .into_iter()
        .find(|e| a206_vault::same_name(&e.record.draft.name, name))
        .ok_or_else(|| anyhow::anyhow!("no environment is named {name:?}"))
}

fn print(environments: &[EnvironmentState]) {
    if environments.is_empty() {
        println!("No environments");
        return;
    }
    for e in environments {
        let d = &e.record.draft;
        let state = environments::state_words(e).to_lowercase();
        println!(
            "{}\t{}\ticon {}\tcolour {}\tlocks after {} min without input",
            d.name, state, d.icon, d.color, d.lock_minutes
        );
    }
}

pub fn run(root: &Path, action: EnvironmentsAction) -> Result<()> {
    // The window is a desktop process: a headless build's would exit at
    // once. Refuse before anything reaches (or starts) the vault broker.
    if let EnvironmentsAction::Open { drawn, .. } = &action {
        let (built, feature) = match drawn.by_gpui() {
            true => (cfg!(feature = "gpui"), "gpui"),
            false => (cfg!(feature = "desktop"), "desktop"),
        };
        if !built {
            bail!("environment windows need the desktop app; build with --features {feature}");
        }
    }
    tokio::runtime::Runtime::new()?.block_on(async move {
        let mut client = connect(root).await?;
        version(&client)?;
        match action {
            EnvironmentsAction::List => print(&list(&mut client).await?),
            EnvironmentsAction::Create {
                name,
                icon,
                color,
                lock_minutes,
            } => {
                let draft = EnvironmentDraft {
                    name,
                    icon,
                    color,
                    lock_minutes,
                };
                draft.check()?;
                step_up(&mut client).await?;
                let Reply::Environment(record) =
                    client.call(Request::CreateEnvironment { draft }).await?
                else {
                    bail!("unexpected broker reply");
                };
                println!("Created environment {}", record.draft.name);
            }
            EnvironmentsAction::Change {
                name,
                rename,
                icon,
                color,
                lock_minutes,
            } => {
                let found = find(&mut client, &name).await?;
                let mut draft = found.record.draft;
                draft.name = rename.unwrap_or(draft.name);
                draft.icon = icon.unwrap_or(draft.icon);
                draft.color = color.unwrap_or(draft.color);
                draft.lock_minutes = lock_minutes.unwrap_or(draft.lock_minutes);
                draft.check()?;
                client
                    .call(Request::UpdateEnvironment {
                        id: found.record.id,
                        draft,
                    })
                    .await?;
                println!("Changed environment {name}");
            }
            EnvironmentsAction::Unlock { name } => {
                let found = find(&mut client, &name).await?;
                step_up(&mut client).await?;
                environments::unlock(&mut client, root, found.record.id).await?;
                println!(
                    "Unlocked environment {}; its gateway serves {}",
                    found.record.draft.name,
                    environments::root(root, found.record.id).display()
                );
            }
            EnvironmentsAction::Open { name, drawn } => {
                let found = find(&mut client, &name).await?;
                let renderer = if drawn.by_gpui() {
                    Renderer::Gpui
                } else {
                    Renderer::Dioxus
                };
                let opened = environments::open_window(root, found.record.id, renderer).await;
                match renderer {
                    Renderer::Gpui => {
                        opened
                            .context("it did not open; `--webview` opens it in the earlier app")?;
                    }
                    Renderer::Dioxus => opened?,
                }
                println!(
                    "Opened environment {} in its own window",
                    found.record.draft.name
                );
            }
            EnvironmentsAction::Lock { name } => {
                let found = find(&mut client, &name).await?;
                client
                    .call(Request::LockEnvironment {
                        id: found.record.id,
                    })
                    .await?;
                println!("Locked environment {}", found.record.draft.name);
            }
            EnvironmentsAction::LockAll => {
                client.call(Request::LockEnvironments).await?;
                println!("Locked every environment");
            }
            EnvironmentsAction::Delete { name, yes } => {
                if !yes {
                    bail!("deleting an environment cannot be undone; pass --yes to confirm");
                }
                let found = find(&mut client, &name).await?;
                step_up(&mut client).await?;
                client
                    .call(Request::DeleteEnvironment {
                        id: found.record.id,
                    })
                    .await?;
                println!("Deleted environment {}", found.record.draft.name);
            }
        }
        Ok(())
    })
}
