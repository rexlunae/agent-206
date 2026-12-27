//! `agent206 agents`: list, show, create, edit, disable, enable and delete
//! the gateway's agents (AGT-005), and start a conversation with one on a
//! project it is staffed on.
//!
//! An agent is edited as the TOML file the gateway keeps. `show` prints that
//! file and, on stderr, its digest; `edit` sends the change guarded by the
//! digest of the version the user opened, so an agent changed elsewhere in
//! between is refused with a conflict rather than overwritten.
use a206_core::{
    Agent, AgentDraft, Agents, Command, Reply,
    migration::{AgentSource, KeptBecause, MigrationNote, MigrationPlan, OldFileKind},
};
use a206_runtime::{agents, client::Client};
use anyhow::{Context, Result, bail};
use clap::Subcommand;
use std::path::{Path, PathBuf};

#[derive(Debug, Subcommand)]
pub enum AgentsAction {
    /// Print one agent's file.
    Show {
        /// The agent's ID: its file name without `.toml`.
        id: String,
    },
    /// Create an agent from a file, or from a template in your editor.
    Create {
        /// The new agent's ID: 1–64 lowercase letters, digits, `-` or `_`.
        id: String,
        /// Read the agent file from here (`-` for standard input) instead of
        /// opening an editor.
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Edit an agent in your editor, or replace it from a file.
    Edit {
        id: String,
        /// Read the new agent file from here (`-` for standard input)
        /// instead of opening an editor; needs `--digest`.
        #[arg(long, requires = "digest")]
        file: Option<PathBuf>,
        /// The digest `agents show` printed for the version the file was
        /// made from.
        #[arg(long, requires = "file")]
        digest: Option<String>,
    },
    /// Stop an agent from starting conversations or runs and from taking
    /// new tickets. Its conversations and open tickets stay, waiting until
    /// it is enabled again.
    Disable { id: String },
    /// Let a disabled agent work again.
    Enable { id: String },
    /// Delete an agent staffed on no project.
    Delete {
        id: String,
        /// The digest `agents show` printed, so a version changed since is
        /// not deleted.
        #[arg(long)]
        digest: String,
    },
    /// Offer a project's SOUL.md and IDENTITY.md as its default agent's
    /// personality: print both, and save only if you answer yes.
    Personality {
        /// The project's ID or exact name.
        #[arg(long)]
        project: String,
    },
    /// Start a conversation with an agent on a project it is staffed on,
    /// and print the conversation's ID.
    Start {
        id: String,
        /// The project's ID or exact name.
        #[arg(long)]
        project: String,
        #[arg(long, default_value = "New conversation")]
        title: String,
    },
    /// Move agent profiles, teams and conversations started before agents
    /// over to agents. Without options, print what would change and the
    /// plan's digest; nothing changes until you apply that digest.
    Migrate {
        /// Apply the plan with this digest, as printed.
        #[arg(long, conflicts_with = "remove_old")]
        apply: Option<String>,
        /// Remove the migrated profile and team files the plan with this
        /// digest lists.
        #[arg(long)]
        remove_old: Option<String>,
    },
}

/// What `create` opens in the editor: the required fields, and the optional
/// ones commented out (AGT-002).
const TEMPLATE: &str = r#"# A new agent. Lines starting with `#` are ignored.
name = ""
# What the agent is responsible for, and what it is not.
role = ""
# chat, plan, code, review, research, operate or manage.
function = "chat"
# personality = ""
# instructions = ""
# model = ""
# avatar = ""
# capabilities = []
# routes = []
# reviewers = []
# skills = []
# max_active = 1
"#;

pub async fn run(client: &Client, action: Option<AgentsAction>) -> Result<()> {
    let Some(action) = action else {
        print!("{}", render(&list(client).await?)?);
        return Ok(());
    };
    match action {
        AgentsAction::Show { id } => {
            let agent = agent(client, &id).await?;
            print!("{}", agents::to_toml(agent.definition)?);
            eprintln!(
                "digest {}; edit with `agent206 agents edit {id}`, or `--file FILE --digest {}`",
                agent.digest, agent.digest
            );
            Ok(())
        }
        AgentsAction::Create { id, file } => {
            let draft = match file {
                Some(file) => agents::from_toml(&id, &read(&file)?)?,
                None => match edited(TEMPLATE)? {
                    Some(edit) => {
                        return match agents::from_toml(&id, &edit.text) {
                            Ok(draft) => {
                                let saved = save(client, draft, None).await;
                                edit.kept_unless(saved, Some(&id))
                            }
                            Err(error) => edit.kept_unless(Err(error.into()), None),
                        };
                    }
                    None => bail!("the template was not changed; no agent was created"),
                },
            };
            save(client, draft, None).await
        }
        AgentsAction::Edit {
            id,
            file: Some(file),
            digest: Some(digest),
        } => save(client, agents::from_toml(&id, &read(&file)?)?, Some(digest)).await,
        AgentsAction::Edit { id, .. } => {
            let agent = agent(client, &id).await?;
            let text = agents::to_toml(agent.definition)?;
            match edited(&text)? {
                Some(edit) => match agents::from_toml(&id, &edit.text) {
                    Ok(draft) => {
                        let saved = save(client, draft, Some(agent.digest)).await;
                        edit.kept_unless(saved, Some(&id))
                    }
                    Err(error) => edit.kept_unless(Err(error.into()), None),
                },
                None => {
                    eprintln!("no changes");
                    Ok(())
                }
            }
        }
        AgentsAction::Disable { id } => enabled(client, &id, false).await,
        AgentsAction::Enable { id } => enabled(client, &id, true).await,
        AgentsAction::Delete { id, digest } => ok(client
            .call(Command::DeleteAgent {
                id,
                expected_digest: digest,
            })
            .await?),
        AgentsAction::Personality { project } => {
            let project = crate::native::project_id(client, &project).await?;
            let proposal = match client
                .call(Command::PersonalityProposal { project })
                .await?
            {
                Reply::PersonalityProposal(proposal) => *proposal,
                Reply::Error(report) => return Err(report.into()),
                _ => bail!("gateway did not send a personality proposal"),
            };
            let files: Vec<&str> = proposal.files.iter().map(|f| f.path.as_str()).collect();
            match accepted(&proposal.agent, &proposal.personality, &files.join(" and "))? {
                Some(draft) => save(client, draft, Some(proposal.agent.digest)).await,
                None => Ok(()),
            }
        }
        AgentsAction::Migrate { apply, remove_old } => {
            let command = match (apply, remove_old) {
                (Some(digest), _) => Command::ApplyMigration { digest },
                (None, Some(digest)) => Command::ConfirmMigration { digest },
                (None, None) => Command::MigrationPlan,
            };
            match client.call(command).await? {
                Reply::Migration(plan) => {
                    print!("{}", render_plan(&plan));
                    Ok(())
                }
                Reply::Error(report) => Err(report.into()),
                _ => bail!("gateway did not send the migration plan"),
            }
        }
        AgentsAction::Start { id, project, title } => {
            let project = crate::native::project_id(client, &project).await?;
            match client
                .call(Command::StartAgentConversation {
                    project,
                    agent: id,
                    title,
                })
                .await?
            {
                Reply::Thread(thread) => {
                    println!("{}", thread.id);
                    Ok(())
                }
                Reply::Error(report) => Err(report.into()),
                _ => bail!("gateway did not start the conversation"),
            }
        }
    }
}

async fn list(client: &Client) -> Result<Agents> {
    match client.call(Command::Agents).await? {
        Reply::Agents(agents) => Ok(agents),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("gateway did not list agents"),
    }
}

async fn agent(client: &Client, id: &str) -> Result<Agent> {
    match client.call(Command::Agent { id: id.into() }).await? {
        Reply::Agent(agent) => Ok(*agent),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("gateway did not send the agent"),
    }
}

async fn save(client: &Client, draft: AgentDraft, expected_digest: Option<String>) -> Result<()> {
    ok(client
        .call(Command::SaveAgent {
            draft,
            expected_digest,
        })
        .await?)
}

/// Turn an agent on or off, guarded by the digest of the version just read.
async fn enabled(client: &Client, id: &str, enabled: bool) -> Result<()> {
    let agent = agent(client, id).await?;
    if agent.definition.disabled != enabled {
        return Ok(());
    }
    let mut draft = agent.definition;
    draft.disabled = !enabled;
    save(client, draft, Some(agent.digest)).await
}

fn ok(reply: Reply) -> Result<()> {
    match reply {
        Reply::Ok => Ok(()),
        Reply::Error(report) => Err(report.into()),
        _ => bail!("unexpected gateway reply"),
    }
}

/// The migration plan as the user reviews it: what each step changes,
/// what stays and why, and the command that applies exactly this plan.
fn render_plan(plan: &MigrationPlan) -> String {
    let mut out = String::new();
    let mut line = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };
    for planned in &plan.agents {
        let draft = &planned.draft;
        let from = match &planned.source {
            AgentSource::Profile {
                profile,
                coordinates,
                member_of,
            } => {
                let mut from = format!("profile {profile}");
                if !coordinates.is_empty() {
                    from.push_str(&format!(", coordinating team {}", coordinates.join(", ")));
                }
                if !member_of.is_empty() {
                    from.push_str(&format!(", member of team {}", member_of.join(", ")));
                }
                from
            }
            AgentSource::Conversations { projects, mode } => {
                let projects: Vec<String> = projects.iter().map(|p| p.to_string()).collect();
                format!(
                    "{} conversations of project {}",
                    mode.label(),
                    projects.join(", ")
                )
            }
        };
        line(format!(
            "create agent {} ({}, {}) from {from}",
            draft.id,
            draft.name,
            draft.function.label()
        ));
        if !draft.routes.is_empty() {
            line(format!("  hands tickets to {}", draft.routes.join(", ")));
        }
        // What it is granted on every project, beyond each staffing (D-14).
        if !draft.everywhere.is_empty() {
            let granted: Vec<String> = draft.everywhere.iter().map(|c| format!("{c:?}")).collect();
            line(format!("  may on every project: {}", granted.join(", ")));
        }
    }
    for staffing in &plan.staffing {
        let capabilities: Vec<String> = staffing
            .capabilities
            .iter()
            .map(|c| format!("{c:?}"))
            .collect();
        line(format!(
            "staff {} on project {}{} with {}",
            staffing.agent,
            staffing.project,
            if staffing.default {
                " as its default"
            } else {
                ""
            },
            if capabilities.is_empty() {
                "no capabilities".to_owned()
            } else {
                capabilities.join(", ")
            }
        ));
    }
    for conversation in &plan.conversations {
        line(format!(
            "attach conversation {} \"{}\" to {}",
            conversation.conversation, conversation.title, conversation.agent
        ));
    }
    for note in &plan.notes {
        line(match note {
            MigrationNote::NoProject {
                conversation,
                title,
            } => format!(
                "keep conversation {conversation} \"{title}\" without an agent: it is outside any project"
            ),
            MigrationNote::IdTaken { profile } => format!(
                "skip profile {profile}: an agent already has its ID, or it changed after it was migrated"
            ),
            MigrationNote::Unreadable { file, reason } => {
                format!("skip {file}: it could not be read ({reason})")
            }
            MigrationNote::NoMode { profile } => {
                format!("profile {profile} names no mode; its agent takes Chat's function")
            }
            MigrationNote::MissingMember { team, member } => {
                format!("team {team} names {member}, which is not migrated, so it is left out")
            }
            MigrationNote::ProjectFull {
                project,
                conversations,
            } => format!(
                "keep {conversations} conversations of project {project} without an agent: it staffs the most agents it may"
            ),
            MigrationNote::Narrowed { agent, dropped } => {
                let dropped: Vec<String> = dropped.iter().map(|c| format!("{c:?}")).collect();
                format!(
                    "agent {agent} is created without {}: its function does not allow them",
                    dropped.join(", ")
                )
            }
            MigrationNote::Invalid { agent, reason } => {
                format!("skip agent {agent}: it would not be a valid agent ({reason})")
            }
            MigrationNote::NoRoom { agent } => {
                format!("skip agent {agent}: the gateway holds the most agents it may")
            }
            MigrationNote::TeamIncomplete { team, agent } => format!(
                "skip agent {agent}: another agent of team {team} is skipped, and a team moves whole"
            ),
            MigrationNote::Kept { kind, id, why } => {
                let kind = match kind {
                    OldFileKind::Profile => "profile",
                    OldFileKind::Team => "team",
                };
                match why {
                    KeptBecause::AgentMissing => format!(
                        "keep {kind} file {id}: the agent it became no longer exists, so it is the only copy"
                    ),
                    KeptBecause::WorkItems { count } => format!(
                        "keep {kind} file {id}: {count} work items not yet started are assigned to it"
                    ),
                    KeptBecause::Team { team } => {
                        format!("keep {kind} file {id}: team {team} stays and reads it")
                    }
                }
            }
        });
    }
    for file in &plan.old_files {
        let kind = match file.kind {
            OldFileKind::Profile => "profile",
            OldFileKind::Team => "team",
        };
        line(format!(
            "migrated {kind} file {} waits for removal",
            file.id
        ));
    }
    if !plan.is_empty() {
        line(format!(
            "apply with: agent206 agents migrate --apply {}",
            plan.digest
        ));
    } else if !plan.old_files.is_empty() {
        line(format!(
            "remove the migrated files with: agent206 agents migrate --remove-old {}",
            plan.digest
        ));
    } else {
        line("nothing to migrate".to_owned());
    }
    out
}

fn render(agents: &Agents) -> Result<String> {
    Ok(toml::to_string_pretty(agents)?)
}

/// The text of `file`, or of standard input for `-`, bounded as the gateway
/// bounds agent files.
fn read(file: &Path) -> Result<String> {
    use std::io::Read as _;
    let limit = a206_core::agents::MAX_FILE;
    let mut text = String::new();
    let read = if file == Path::new("-") {
        std::io::stdin().take(limit + 1).read_to_string(&mut text)
    } else {
        std::fs::File::open(file).and_then(|f| f.take(limit + 1).read_to_string(&mut text))
    }
    .with_context(|| format!("could not read {}", file.display()))?;
    if read as u64 > limit {
        bail!(
            "{} is larger than an agent file may be ({limit} bytes)",
            file.display()
        );
    }
    Ok(text)
}

/// The user's edit, in the file they wrote it in. The file is removed when
/// this is dropped, so only [`Edit::kept_unless`] decides its fate.
struct Edit {
    text: String,
    file: tempfile::NamedTempFile,
}
impl Edit {
    /// `result`, removing the file if it succeeded and otherwise keeping it
    /// and naming it, so an edit the gateway refused is not lost. `sent`
    /// names the agent when the edit reached the gateway, whose save may
    /// then have happened without being confirmed.
    fn kept_unless(self, result: Result<()>, sent: Option<&str>) -> Result<()> {
        result.map_err(|error| keep(self.file, error, sent))
    }
}

/// `error`, after keeping `file` and naming it. `sent` names the agent
/// when the edit was sent to the gateway: an unconfirmed save is not
/// called unsaved, and the user is pointed at what the gateway now has.
fn keep(file: tempfile::NamedTempFile, error: anyhow::Error, sent: Option<&str>) -> anyhow::Error {
    let outcome = match sent {
        None => "nothing was sent to the gateway".to_owned(),
        Some(id) => format!(
            "the gateway did not confirm the save; `agent206 agents show {id}` shows what it has"
        ),
    };
    match file.keep() {
        Ok((_, path)) => error.context(format!(
            "{outcome}; your edit is in {}, and `--file` can send it once it is fixed",
            path.display()
        )),
        Err(kept) => error.context(format!(
            "{outcome}, and your edit could not be kept: {}",
            kept.error
        )),
    }
}

/// Open `text` in the user's editor and read back what they wrote; `None`
/// if they left it unchanged. Once the editor ran, a failure keeps the file
/// and names it.
fn edited(text: &str) -> Result<Option<Edit>> {
    use std::io::Write as _;
    let mut file = tempfile::Builder::new()
        .prefix("agent206-agent-")
        .suffix(".toml")
        .tempfile()?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    let editor = editor();
    let Some((program, arguments)) = shlex::split(&editor)
        .filter(|words| !words.is_empty())
        .map(|mut words| (words.remove(0), words))
    else {
        bail!("could not read the editor command `{editor}`; check its quotes");
    };
    let status = std::process::Command::new(&program)
        .args(arguments)
        .arg(file.path())
        .status()
        .with_context(|| format!("could not start the editor `{editor}`"))?;
    if !status.success() {
        return Err(keep(
            file,
            anyhow::anyhow!("the editor `{editor}` exited with {status}"),
            None,
        ));
    }
    let changed = match read(file.path()) {
        Ok(changed) => changed,
        Err(error) => return Err(keep(file, error, None)),
    };
    if changed == text {
        return Ok(None);
    }
    Ok(Some(Edit {
        text: changed,
        file,
    }))
}

/// Show `personality`, read from `sources`, beside `agent`'s current one
/// and ask whether it should replace it (AGT-024). On a yes, the update to
/// save, guarded by `agent.digest`; otherwise `None`, and nothing is saved.
pub(crate) fn accepted(
    agent: &Agent,
    personality: &str,
    sources: &str,
) -> Result<Option<AgentDraft>> {
    print!("{}", review(agent, personality, sources));
    if !confirmed()? {
        eprintln!("nothing was saved");
        return Ok(None);
    }
    let mut draft = agent.definition.clone();
    draft.personality = Some(personality.to_owned());
    Ok(Some(draft))
}

/// What the user reviews before a proposed personality replaces the
/// agent's current one.
fn review(agent: &Agent, personality: &str, sources: &str) -> String {
    let agent = &agent.definition;
    let current = agent.personality.as_deref().unwrap_or("(none)");
    crate::native::terminal_safe(&format!(
        "Default agent: {} ({})\n\nCurrent personality:\n{current}\n\nProposed personality, from {sources}:\n{personality}\n\n",
        agent.name, agent.id,
    ))
}

/// Whether the user answers yes on standard input; a closed input is no.
fn confirmed() -> Result<bool> {
    use std::io::Write as _;
    eprint!("Replace the personality? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes"))
}

/// `$VISUAL`, then `$EDITOR`, then `vi`.
fn editor() -> String {
    ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "vi".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::{AgentSummary, ErrorKind, ErrorReport, Function, ProfileProblem};

    #[test]
    fn agents_and_unusable_files_are_listed_as_toml() {
        let id = format!("a{}", uuid::Uuid::new_v4().simple());
        let message = uuid::Uuid::new_v4().to_string();
        let listing = Agents {
            agents: vec![AgentSummary {
                id: id.clone(),
                name: id.clone(),
                function: Function::Review,
                avatar: None,
                disabled: true,
                routes: vec![],
                capabilities: None,
                digest: String::new(),
            }],
            problems: vec![ProfileProblem {
                file: "broken.toml".into(),
                error: ErrorReport::new(ErrorKind::InvalidRequest, message.clone()),
            }],
        };
        let parsed: toml::Table = toml::from_str(&render(&listing).unwrap()).unwrap();
        assert_eq!(parsed["agents"][0]["id"].as_str(), Some(id.as_str()));
        assert_eq!(parsed["agents"][0]["function"].as_str(), Some("review"));
        assert_eq!(parsed["agents"][0]["disabled"].as_bool(), Some(true));
        assert_eq!(
            parsed["problems"][0]["error"]["message"].as_str(),
            Some(message.as_str())
        );
    }

    #[test]
    fn a_migration_plan_reads_as_its_changes_and_the_command_that_applies_it() {
        let project = uuid::Uuid::new_v4();
        let digest = "d".repeat(64);
        let plan = MigrationPlan {
            digest: digest.clone(),
            agents: vec![a206_core::migration::PlannedAgent {
                draft: agents::from_toml(
                    "lead",
                    "name = \"Lead\"\nrole = \"Leads.\"\nfunction = \"manage\"\nroutes = [\"reviewer\"]\neverywhere = [\"spawn_agent\"]\n",
                )
                .unwrap(),
                source: AgentSource::Profile {
                    profile: "lead".into(),
                    coordinates: vec!["crew".into()],
                    member_of: vec![],
                },
            }],
            staffing: vec![],
            conversations: vec![],
            notes: vec![MigrationNote::NoProject {
                conversation: project,
                title: "Loose".into(),
            }],
            old_files: vec![],
        };
        let shown = render_plan(&plan);
        assert!(
            shown.contains(
                "create agent lead (Lead, Manage) from profile lead, coordinating team crew"
            ),
            "{shown}"
        );
        assert!(shown.contains("hands tickets to reviewer"), "{shown}");
        assert!(
            shown.contains("may on every project: SpawnAgent"),
            "{shown}"
        );
        assert!(shown.contains("outside any project"), "{shown}");
        assert!(
            shown.ends_with(&format!("agent206 agents migrate --apply {digest}\n")),
            "{shown}"
        );
        let done = MigrationPlan {
            digest: digest.clone(),
            old_files: vec![a206_core::migration::OldFile {
                kind: OldFileKind::Team,
                id: "crew".into(),
                digest: String::new(),
            }],
            ..MigrationPlan::default()
        };
        let shown = render_plan(&done);
        assert!(
            shown.contains("migrated team file crew waits for removal"),
            "{shown}"
        );
        assert!(
            shown.ends_with(&format!("--remove-old {digest}\n")),
            "{shown}"
        );
    }

    #[test]
    fn the_template_is_refused_until_its_required_fields_are_filled() {
        assert!(agents::from_toml("new", TEMPLATE).is_err());
        let filled = TEMPLATE
            .replace("name = \"\"", "name = \"Reviewer\"")
            .replace("role = \"\"", "role = \"Reviews changes.\"");
        let draft = agents::from_toml("new", &filled).unwrap();
        assert_eq!(draft.function, Function::Chat);
        assert_eq!(draft.max_active, 1);
        assert!(draft.model.is_none());
    }

    #[test]
    fn a_shown_file_reads_back_as_the_same_agent() {
        let model = uuid::Uuid::new_v4().to_string();
        let text = format!(
            "name = \"Coder\"\nrole = \"Writes code.\"\nfunction = \"code\"\n\
             model = \"{model}\"\nroutes = [\"reviewer\"]\nmax_active = 2\ndisabled = true\n"
        );
        let draft = agents::from_toml("coder", &text).unwrap();
        assert_eq!(
            draft.model.as_ref().map(|m| m.model.as_str()),
            Some(model.as_str())
        );
        let shown = agents::to_toml(draft.clone()).unwrap();
        assert_eq!(agents::from_toml("coder", &shown).unwrap(), draft);
    }
}
