//! `agent206 staffing`: which agents work on which projects, with the grant,
//! tool settings and budgets each has there (AGT-030), and changes to them.
//!
//! `set` reads the current record, applies only the options given, and sends
//! the change naming the record it read, so a change made elsewhere in
//! between fails with a conflict instead of being overwritten.
use a206_core::{Capability, Command, Reply, Snapshot, Staffing, ToolBudget, ToolPermission};
use a206_runtime::client::Client;
use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use serde::{Deserialize, de::IntoDeserializer};

#[derive(Debug, Subcommand)]
pub enum StaffingAction {
    /// Staff an agent on a project, or change its staffing there. Options
    /// not given keep their current value; a new record starts with no
    /// capabilities, default tool settings and the default run budget.
    Set(SetStaffing),
    /// Remove an agent from a project. Its conversations there stop.
    Remove {
        /// The agent's ID.
        agent: String,
        /// The project's ID or exact name.
        #[arg(long)]
        project: String,
    },
}

#[derive(Debug, Args)]
pub struct SetStaffing {
    /// The agent's ID.
    agent: String,
    /// The project's ID or exact name.
    #[arg(long)]
    project: String,
    /// Grant a capability on this project (repeatable), within the agent's
    /// function and definition.
    #[arg(long, value_parser = capability)]
    allow: Vec<Capability>,
    /// Take a capability away (repeatable).
    #[arg(long, value_parser = capability)]
    revoke: Vec<Capability>,
    /// Set one tool, `NAME=allow|ask|deny`, or `NAME=default` to unset it
    /// (repeatable).
    #[arg(long, value_parser = tool_setting)]
    tool: Vec<(String, Option<ToolPermission>)>,
    /// Model requests per run, 1–256.
    #[arg(long)]
    rounds: Option<u32>,
    /// Tool calls per run, 0–256.
    #[arg(long)]
    tool_calls: Option<u32>,
    /// Model tokens per run, or `none` for no limit.
    #[arg(long, value_parser = limit)]
    tokens: Option<Limit>,
    /// Model tokens per day on this project, or `none` for no limit. Recorded
    /// only: the gateway does not enforce a daily budget yet.
    #[arg(long, value_parser = limit)]
    daily_tokens: Option<Limit>,
    /// Make this the project's default agent (AGT-032). Conversations started
    /// without naming an agent do not use it yet.
    #[arg(long)]
    default: bool,
}

/// A token limit, or none.
#[derive(Debug, Clone, Copy)]
struct Limit(Option<u64>);

fn capability(text: &str) -> Result<Capability, serde::de::value::Error> {
    Capability::deserialize(text.into_deserializer())
}

fn limit(text: &str) -> Result<Limit, std::num::ParseIntError> {
    match text {
        "none" => Ok(Limit(None)),
        number => number.parse().map(|n| Limit(Some(n))),
    }
}

/// Why a `--tool` setting could not be read.
#[derive(Debug, thiserror::Error)]
enum ToolSettingError {
    #[error("expected NAME=allow, NAME=ask, NAME=deny or NAME=default")]
    Shape,
    #[error("unknown permission")]
    Permission(#[source] serde::de::value::Error),
}

fn tool_setting(text: &str) -> Result<(String, Option<ToolPermission>), ToolSettingError> {
    let (name, permission) = text.split_once('=').ok_or(ToolSettingError::Shape)?;
    if name.is_empty() {
        return Err(ToolSettingError::Shape);
    }
    let permission = match permission {
        "default" => None,
        other => Some(
            ToolPermission::deserialize(other.into_deserializer())
                .map_err(ToolSettingError::Permission)?,
        ),
    };
    Ok((name.into(), permission))
}

/// `agent206 staffing [--project P]` lists; the actions change one record.
pub async fn run(
    client: &Client,
    action: Option<StaffingAction>,
    project: Option<String>,
) -> Result<()> {
    let snapshot = snapshot(client).await?;
    match action {
        None => {
            let project = match project {
                Some(selector) => Some(crate::native::select_project(
                    &snapshot.projects,
                    &selector,
                )?),
                None => None,
            };
            print!("{}", render(&snapshot, project)?);
            Ok(())
        }
        Some(StaffingAction::Set(options)) => {
            let project = crate::native::select_project(&snapshot.projects, &options.project)?;
            let expected = current(&snapshot, &options.agent, project);
            let staffing = changed(expected.clone(), project, options);
            ok(client
                .call(Command::SetStaffing { staffing, expected })
                .await?)
        }
        Some(StaffingAction::Remove { agent, project }) => {
            let project = crate::native::select_project(&snapshot.projects, &project)?;
            let Some(expected) = current(&snapshot, &agent, project) else {
                bail!("agent `{agent}` is not staffed on that project");
            };
            ok(client.call(Command::RemoveStaffing { expected }).await?)
        }
    }
}

async fn snapshot(client: &Client) -> Result<Box<Snapshot>> {
    match client.call(Command::Snapshot).await? {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("gateway did not send a snapshot"),
    }
}

fn current(snapshot: &Snapshot, agent: &str, project: uuid::Uuid) -> Option<Staffing> {
    snapshot
        .staffing
        .iter()
        .find(|s| s.agent == agent && s.project == project)
        .cloned()
}

/// `current`, or a new record, with the options given applied.
fn changed(current: Option<Staffing>, project: uuid::Uuid, options: SetStaffing) -> Staffing {
    let mut staffing = current.unwrap_or_else(|| Staffing {
        agent: options.agent.clone(),
        project,
        capabilities: Default::default(),
        tool_permissions: Default::default(),
        budget: ToolBudget::default(),
        daily_tokens: None,
        default: false,
    });
    // What acts beyond the project is granted on the agent: an older
    // record's grant of it counts for nothing and goes with this change.
    staffing.capabilities.retain(|c| c.toward_project());
    staffing.capabilities.extend(options.allow);
    for capability in &options.revoke {
        staffing.capabilities.remove(capability);
    }
    for (tool, permission) in options.tool {
        match permission {
            Some(permission) => staffing.tool_permissions.insert(tool, permission),
            None => staffing.tool_permissions.remove(&tool),
        };
    }
    if let Some(rounds) = options.rounds {
        staffing.budget.rounds = rounds;
    }
    if let Some(tool_calls) = options.tool_calls {
        staffing.budget.tool_calls = tool_calls;
    }
    if let Some(Limit(tokens)) = options.tokens {
        staffing.budget.tokens = tokens;
    }
    if let Some(Limit(daily)) = options.daily_tokens {
        staffing.daily_tokens = daily;
    }
    staffing.default |= options.default;
    staffing
}

fn ok(reply: Reply) -> Result<()> {
    match reply {
        Reply::Ok => Ok(()),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("unexpected gateway reply"),
    }
}

/// The staffing records, on one project or all, as TOML, each with its
/// project's name.
fn render(snapshot: &Snapshot, project: Option<uuid::Uuid>) -> Result<String> {
    #[derive(serde::Serialize)]
    struct Listed<'a> {
        project_name: &'a str,
        #[serde(flatten)]
        staffing: &'a Staffing,
    }
    #[derive(serde::Serialize)]
    struct Listing<'a> {
        staffing: Vec<Listed<'a>>,
    }
    let staffing = snapshot
        .staffing
        .iter()
        .filter(|s| project.is_none_or(|p| s.project == p))
        .map(|staffing| Listed {
            project_name: snapshot
                .projects
                .iter()
                .find(|p| p.id == staffing.project)
                .map_or("", |p| p.name.as_str()),
            staffing,
        })
        .collect();
    Ok(toml::to_string_pretty(&Listing { staffing })?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str]) -> SetStaffing {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            set: SetStaffing,
        }
        let mut argv = vec!["staffing"];
        argv.extend_from_slice(args);
        <Cli as clap::Parser>::try_parse_from(argv).unwrap().set
    }

    #[test]
    fn a_new_record_starts_with_nothing_granted_and_takes_the_options() {
        let project = uuid::Uuid::new_v4();
        let agent = format!("a{}", uuid::Uuid::new_v4().simple());
        let staffing = changed(
            None,
            project,
            options(&[
                &agent,
                "--project",
                "p",
                "--allow",
                "read_workspace",
                "--tool",
                "edit_file=ask",
                "--daily-tokens",
                "5000",
            ]),
        );
        assert_eq!(staffing.agent, agent);
        assert_eq!(staffing.project, project);
        assert_eq!(
            staffing.capabilities,
            [Capability::ReadWorkspace].into_iter().collect()
        );
        assert_eq!(
            staffing.tool_permissions.get("edit_file"),
            Some(&ToolPermission::Ask)
        );
        assert_eq!(staffing.daily_tokens, Some(5000));
        assert_eq!(staffing.budget, ToolBudget::default());
        assert!(!staffing.default);
    }

    #[test]
    fn a_change_keeps_what_its_options_do_not_name() {
        let current = Staffing {
            agent: "coder".into(),
            project: uuid::Uuid::new_v4(),
            // Network acts beyond the project: an older record's grant of
            // it goes with the next change.
            capabilities: [
                Capability::ReadWorkspace,
                Capability::Execute,
                Capability::Network,
            ]
            .into(),
            tool_permissions: [
                ("edit_file".to_owned(), ToolPermission::Allow),
                ("run".to_owned(), ToolPermission::Ask),
            ]
            .into(),
            budget: ToolBudget {
                rounds: 3,
                tool_calls: 4,
                tokens: Some(9),
            },
            daily_tokens: Some(7),
            default: true,
        };
        let staffing = changed(
            Some(current.clone()),
            current.project,
            options(&[
                "coder",
                "--project",
                "p",
                "--revoke",
                "execute",
                "--tool",
                "run=default",
                "--tokens",
                "none",
                "--rounds",
                "5",
            ]),
        );
        assert_eq!(
            staffing.capabilities,
            [Capability::ReadWorkspace].into_iter().collect()
        );
        assert_eq!(
            staffing.tool_permissions,
            [("edit_file".to_owned(), ToolPermission::Allow)].into()
        );
        assert_eq!(staffing.budget.rounds, 5);
        assert_eq!(staffing.budget.tool_calls, 4);
        assert_eq!(staffing.budget.tokens, None);
        assert_eq!(staffing.daily_tokens, Some(7));
        assert!(staffing.default);
    }

    #[test]
    fn malformed_options_are_refused() {
        assert!(tool_setting("edit_file").is_err());
        assert!(tool_setting("=allow").is_err());
        assert!(tool_setting("edit_file=sometimes").is_err());
        assert!(capability("everything").is_err());
        assert!(limit("lots").is_err());
    }
}
