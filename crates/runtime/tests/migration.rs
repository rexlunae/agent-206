//! Moving profiles, teams and conversations without an agent over to agents
//! through the gateway's commands (AGT-080 – AGT-083).
use a206_core::{
    AgentDraft, AgentProfileDraft, AgentTeamDraft, Command, ErrorKind, Function, Id, Mode, Reply,
    migration::{MigrationNote, MigrationPlan, OldFile, OldFileKind},
    profiles::DIRECTORY as PROFILES,
    teams::DIRECTORY as TEAMS,
};
use a206_protocol::Request;
use a206_runtime::gateway::Gateway;

async fn send(gateway: &Gateway, body: Command) -> Reply {
    gateway
        .request(Request {
            id: Id::new_v4(),
            body,
        })
        .await
        .body
}

fn kind(reply: Reply) -> Option<ErrorKind> {
    match reply {
        Reply::Error(report) => Some(report.kind),
        _ => None,
    }
}

fn plan(reply: Reply) -> MigrationPlan {
    match reply {
        Reply::Migration(plan) => *plan,
        other => panic!("expected a migration plan, got {other:?}"),
    }
}

fn profile(id: &str, mode: Option<Mode>, instructions: &str) -> AgentProfileDraft {
    AgentProfileDraft {
        id: id.into(),
        name: format!("{id} name"),
        description: Some(format!("{id} role")),
        mode,
        model: None,
        connection: None,
        capabilities: None,
        instructions: instructions.into(),
    }
}

#[tokio::test]
async fn a_reviewed_migration_is_applied_and_its_old_files_removed_on_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(dir.path()).unwrap();
    let Reply::Project(project) = send(
        &gateway,
        Command::CreateProject {
            name: "Books".into(),
            root: workspace.path().to_path_buf(),
            create: false,
        },
    )
    .await
    else {
        panic!("project creation failed");
    };
    // A deleted agent's ID is not reused: the vault may still name it.
    let carrier = "plan".to_owned();
    let saved = send(
        &gateway,
        Command::SaveAgent {
            draft: AgentDraft {
                id: carrier.clone(),
                name: "Old".into(),
                role: "Old.".into(),
                personality: None,
                function: Function::Plan,
                instructions: String::new(),
                model: None,
                helper_models: vec![],
                capabilities: None,
                everywhere: Default::default(),
                tool_permissions: Default::default(),
                routes: vec![],
                reviewers: vec![],
                skills: vec![],
                max_active: 1,
                effort: None,
                accepts_from: vec![],
                avatar: None,
                disabled: false,
            },
            expected_digest: None,
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    let Reply::Agent(old) = send(
        &gateway,
        Command::Agent {
            id: carrier.clone(),
        },
    )
    .await
    else {
        panic!("agent read failed");
    };
    let deleted = send(
        &gateway,
        Command::DeleteAgent {
            id: carrier.clone(),
            expected_digest: old.digest,
        },
    )
    .await;
    assert_eq!(deleted, Reply::Ok);
    let carrier = format!("{carrier}-2");
    for draft in [
        profile("lead", Some(Mode::Plan), "Lead."),
        profile("reviewer", Some(Mode::Review), "Review."),
    ] {
        let saved = send(
            &gateway,
            Command::SaveAgentProfile {
                draft,
                expected_digest: None,
            },
        )
        .await;
        assert_eq!(saved, Reply::Ok);
    }
    let saved = send(
        &gateway,
        Command::SaveAgentTeam {
            draft: AgentTeamDraft {
                id: "crew".into(),
                name: "Crew".into(),
                description: None,
                coordinator: "lead".into(),
                members: vec!["reviewer".into()],
                instructions: "Work together.".into(),
            },
            expected_digest: None,
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);

    let reviewed = plan(send(&gateway, Command::MigrationPlan).await);
    let ids: Vec<_> = reviewed
        .agents
        .iter()
        .map(|a| a.draft.id.as_str())
        .collect();
    assert_eq!(ids, ["lead", "reviewer", carrier.as_str()]);
    // The project's coordinator conversation is the one to attach.
    assert_eq!(reviewed.conversations.len(), 1);
    assert_eq!(reviewed.conversations[0].conversation, project.manager);
    assert!(reviewed.old_files.is_empty());

    // Only the reviewed plan is applied.
    let stale = send(
        &gateway,
        Command::ApplyMigration {
            digest: "0".repeat(64),
        },
    )
    .await;
    assert_eq!(kind(stale), Some(ErrorKind::Conflict));
    let confirm_early = send(
        &gateway,
        Command::ConfirmMigration {
            digest: reviewed.digest.clone(),
        },
    )
    .await;
    assert_eq!(kind(confirm_early), Some(ErrorKind::InvalidRequest));

    let applied = plan(
        send(
            &gateway,
            Command::ApplyMigration {
                digest: reviewed.digest.clone(),
            },
        )
        .await,
    );
    assert!(applied.is_empty(), "{applied:?}");
    assert!(applied.notes.is_empty(), "{applied:?}");
    let digest = |kind, id: &str| {
        let dir = dir.path().join(match kind {
            OldFileKind::Profile => PROFILES,
            OldFileKind::Team => TEAMS,
        });
        let bytes = std::fs::read(dir.join(format!("{id}.toml"))).unwrap();
        use sha2::Digest;
        sha2::Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let old = |kind, id: &str| OldFile {
        kind,
        id: id.into(),
        digest: digest(kind, id),
    };
    assert_eq!(
        applied.old_files,
        [
            old(OldFileKind::Profile, "lead"),
            old(OldFileKind::Profile, "reviewer"),
            old(OldFileKind::Team, "crew"),
        ]
    );
    // An apply that stopped after writing all of a team's agents, before
    // marking the team, is finished by the next plan.
    let teams_dir = dir.path().join(TEAMS);
    let crew = std::fs::read_to_string(teams_dir.join("crew.migrated")).unwrap();
    std::fs::remove_file(teams_dir.join("crew.migrated")).unwrap();
    let stopped = plan(send(&gateway, Command::MigrationPlan).await);
    // The team stays, so the profiles it reads stay too.
    assert!(stopped.old_files.is_empty(), "{stopped:?}");
    std::fs::write(teams_dir.join("crew.migrating"), &crew).unwrap();
    let resumed = plan(send(&gateway, Command::MigrationPlan).await);
    assert_eq!(resumed, applied);
    std::fs::remove_file(teams_dir.join("crew.migrating")).unwrap();
    std::fs::write(teams_dir.join("crew.migrated"), &crew).unwrap();
    let Reply::Agents(agents) = send(&gateway, Command::Agents).await else {
        panic!("agents listing failed");
    };
    let lead = agents.get("lead").expect("lead is an agent");
    assert_eq!(lead.function, Function::Manage);
    assert!(agents.get("reviewer").is_some());
    let state = gateway.snapshot().unwrap();
    let manager = state
        .threads
        .iter()
        .find(|t| t.id == project.manager)
        .unwrap();
    assert_eq!(
        manager.agent.as_ref().map(|a| a.id.as_str()),
        Some(carrier.as_str())
    );
    let staffed = state
        .staffing
        .iter()
        .find(|s| s.agent == carrier)
        .expect("the carrier is staffed");
    assert_eq!(staffed.project, project.id);
    assert!(staffed.default);
    // The staffing holds what the conversation held toward the project; the
    // rest, such as the coordinator's Web default (D-24), goes on the agent.
    let toward: std::collections::BTreeSet<_> = manager
        .grant
        .capabilities
        .iter()
        .filter(|c| c.toward_project())
        .copied()
        .collect();
    assert_eq!(staffed.capabilities, toward);
    // Nothing is left to apply.
    let again = send(
        &gateway,
        Command::ApplyMigration {
            digest: applied.digest.clone(),
        },
    )
    .await;
    assert_eq!(kind(again), Some(ErrorKind::InvalidRequest));

    // A profile changed after it was migrated is kept.
    let Reply::AgentProfiles(profiles) = send(&gateway, Command::AgentProfiles).await else {
        panic!("profile listing failed");
    };
    let reviewer = profiles.get("reviewer").unwrap().digest.clone();
    let saved = send(
        &gateway,
        Command::SaveAgentProfile {
            draft: profile("reviewer", Some(Mode::Review), "Review again."),
            expected_digest: Some(reviewer),
        },
    )
    .await;
    assert_eq!(saved, Reply::Ok);
    let after_edit = plan(send(&gateway, Command::MigrationPlan).await);
    assert_eq!(
        after_edit.old_files,
        [
            old(OldFileKind::Profile, "lead"),
            old(OldFileKind::Team, "crew"),
        ]
    );
    assert_eq!(
        after_edit.notes,
        [MigrationNote::IdTaken {
            profile: "reviewer".into()
        }]
    );
    let stale = send(
        &gateway,
        Command::ConfirmMigration {
            digest: applied.digest.clone(),
        },
    )
    .await;
    assert_eq!(kind(stale), Some(ErrorKind::Conflict));

    let confirmed = plan(
        send(
            &gateway,
            Command::ConfirmMigration {
                digest: after_edit.digest.clone(),
            },
        )
        .await,
    );
    assert!(confirmed.old_files.is_empty());
    let profiles_dir = dir.path().join(PROFILES);
    assert!(!profiles_dir.join("lead.toml").exists());
    assert!(!profiles_dir.join("lead.migrated").exists());
    assert!(!dir.path().join(TEAMS).join("crew.toml").exists());
    assert!(profiles_dir.join("reviewer.toml").exists());
}
