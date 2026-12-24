//! `agent206 graph`: decision graphs (docs/spec/graphs.md, GRF-060): list,
//! show, save from a TOML or JSON file, enable, disable and delete.
//!
//! A graph belongs to an agent (`--agent ID`), a project (`--project ID`)
//! or, with neither, the gateway.
use a206_core::{
    Command, Reply,
    graphs::{GraphDetail, GraphDraft, GraphOutcome, GraphOwner, GraphSummary, Replaces},
};
use a206_runtime::client::Client;
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use std::path::PathBuf;

/// Whose graph: an agent's, a project's, or else the gateway's.
#[derive(Debug, Args)]
pub struct Owner {
    /// The agent whose graph it is.
    #[arg(long, conflicts_with = "project")]
    agent: Option<String>,
    /// The project whose graph it is (for its conversations without an agent).
    #[arg(long)]
    project: Option<uuid::Uuid>,
}
impl Owner {
    fn owner(&self) -> GraphOwner {
        match (&self.agent, self.project) {
            (Some(agent), _) => GraphOwner::Agent {
                agent: agent.clone(),
            },
            (None, Some(project)) => GraphOwner::Project { project },
            (None, None) => GraphOwner::Gateway,
        }
    }
    fn given(&self) -> bool {
        self.agent.is_some() || self.project.is_some()
    }
}

#[derive(Debug, Subcommand)]
pub enum GraphAction {
    /// List every graph, or one owner's.
    List {
        #[command(flatten)]
        owner: Owner,
    },
    /// Show a graph and its latest runs.
    Show {
        name: String,
        #[command(flatten)]
        owner: Owner,
    },
    /// Save a graph from a TOML or JSON file, replacing one of the same name.
    Save {
        file: PathBuf,
        #[command(flatten)]
        owner: Owner,
    },
    /// Let a graph run again.
    Enable {
        name: String,
        #[command(flatten)]
        owner: Owner,
    },
    /// Stop a graph from running; its owner's agent cannot enable it.
    Disable {
        name: String,
        #[command(flatten)]
        owner: Owner,
    },
    /// Delete a graph and its run history.
    Delete {
        name: String,
        #[command(flatten)]
        owner: Owner,
    },
}

pub async fn run(client: &Client, action: GraphAction) -> Result<()> {
    match action {
        GraphAction::List { owner } => {
            let owner = owner.given().then(|| owner.owner());
            match client.call(Command::Graphs { owner }).await? {
                Reply::Graphs(graphs) => print!("{}", render_list(&graphs)),
                Reply::Error(report) => return Err(report.into()),
                _ => bail!("unexpected gateway reply"),
            }
        }
        GraphAction::Show { name, owner } => {
            let detail = detail(
                client
                    .call(Command::Graph {
                        owner: owner.owner(),
                        name,
                    })
                    .await?,
            )?;
            print!("{}", render_detail(&detail)?);
        }
        GraphAction::Save { file, owner } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("could not read {}", file.display()))?;
            let draft: GraphDraft = if file.extension().is_some_and(|e| e == "json") {
                serde_json::from_str(&text).context("the file is not a valid graph")?
            } else {
                toml::from_str(&text).context("the file is not a valid graph")?
            };
            let detail = detail(
                client
                    .call(Command::SaveGraph {
                        owner: owner.owner(),
                        draft,
                        // `save` writes the file's graph over the last one.
                        replaces: Replaces::Any,
                    })
                    .await?,
            )?;
            println!(
                "Saved {} (revision {}{}).",
                detail.graph.draft.name,
                detail.graph.revision,
                if detail.graph.enabled {
                    ""
                } else {
                    ", disabled"
                }
            );
        }
        GraphAction::Enable { name, owner } => set_enabled(client, name, owner, true).await?,
        GraphAction::Disable { name, owner } => set_enabled(client, name, owner, false).await?,
        GraphAction::Delete { name, owner } => {
            match client
                .call(Command::DeleteGraph {
                    owner: owner.owner(),
                    name: name.clone(),
                })
                .await?
            {
                Reply::Ok => println!("Deleted {name}."),
                Reply::Error(report) => return Err(report.into()),
                _ => bail!("unexpected gateway reply"),
            }
        }
    }
    Ok(())
}

async fn set_enabled(client: &Client, name: String, owner: Owner, enabled: bool) -> Result<()> {
    let detail = detail(
        client
            .call(Command::SetGraphEnabled {
                owner: owner.owner(),
                name,
                enabled,
            })
            .await?,
    )?;
    let state = if detail.graph.enabled {
        "enabled"
    } else {
        "disabled"
    };
    println!("{} is {state}.", detail.graph.draft.name);
    Ok(())
}

fn detail(reply: Reply) -> Result<GraphDetail> {
    match reply {
        Reply::Graph(detail) => Ok(*detail),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("unexpected gateway reply"),
    }
}

fn owner_name(owner: &GraphOwner) -> String {
    match owner {
        GraphOwner::Agent { agent } => format!("agent {agent}"),
        GraphOwner::Project { project } => format!("project {project}"),
        GraphOwner::Gateway => "gateway".into(),
    }
}

/// One line per graph: owner, name, revision, state, run counts.
fn render_list(graphs: &[GraphSummary]) -> String {
    if graphs.is_empty() {
        return "No decision graphs.\n".to_owned();
    }
    graphs
        .iter()
        .map(|graph| {
            format!(
                "{}\t{}\trevision {}\t{}\t{} completed, {} handed back, {} cancelled\n",
                owner_name(&graph.owner),
                graph.name,
                graph.revision,
                if graph.enabled { "enabled" } else { "disabled" },
                graph.counts.completed,
                graph.counts.handed_back,
                graph.counts.cancelled,
            )
        })
        .collect()
}

/// The graph as JSON, then its latest runs, one per line.
fn render_detail(detail: &GraphDetail) -> Result<String> {
    let graph = &detail.graph;
    let mut text = format!(
        "{} ({}), revision {}, {}\n{}\n\nRuns:\n",
        graph.draft.name,
        owner_name(&graph.owner),
        graph.revision,
        if graph.enabled { "enabled" } else { "disabled" },
        serde_json::to_string_pretty(&graph.draft)?,
    );
    if detail.runs.is_empty() {
        text.push_str("(none)\n");
    }
    for run in &detail.runs {
        let outcome = match &run.outcome {
            GraphOutcome::Running => "running".to_owned(),
            GraphOutcome::Completed { node } => format!("completed at {node}"),
            GraphOutcome::HandedBack { why } => format!("handed back: {why}"),
            GraphOutcome::Cancelled => "cancelled".to_owned(),
        };
        text.push_str(&format!(
            "{}\trevision {}\t{}\t{}\n",
            run.started_at,
            run.revision,
            run.path.join(" > "),
            outcome
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::graphs::GraphCounts;

    #[test]
    fn graphs_are_listed_with_their_owner_state_and_runs() {
        assert_eq!(render_list(&[]), "No decision graphs.\n");
        let graph = GraphSummary {
            owner: GraphOwner::Agent {
                agent: "coder".into(),
            },
            name: "build".into(),
            description: String::new(),
            revision: 3,
            enabled: false,
            nodes: 2,
            saved_at: 0,
            counts: GraphCounts {
                completed: 4,
                handed_back: 1,
                cancelled: 0,
            },
        };
        assert_eq!(
            render_list(&[graph]),
            "agent coder\tbuild\trevision 3\tdisabled\t4 completed, 1 handed back, 0 cancelled\n"
        );
    }

    #[test]
    fn a_graph_file_reads_as_toml() {
        let draft: GraphDraft = toml::from_str(
            r#"
name = "build"
start = "build"
[nodes.build]
kind = "tool"
tool = "execute_command"
arguments = { command = "cargo build" }
branches = [{ when = [{ if = "succeeded" }], to = "done" }]
[nodes.done]
kind = "finish"
result = "built"
"#,
        )
        .unwrap();
        assert_eq!(draft.nodes.len(), 2);
    }
}
