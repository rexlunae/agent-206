//! Permissions tie to a project only where they act on it (D-14, AGT-011,
//! AGT-030): a project's staffing grants what acts on that project, and the
//! agent itself grants the rest, on every project it is staffed on. Every
//! identifier is generated at runtime.
mod support;

use a206_core::{agents::*, *};
use support::*;

type Gateway = a206_runtime::gateway::Gateway;

fn draft(id: &str, everywhere: &[Capability]) -> AgentDraft {
    draft_setting(id, everywhere, &[])
}

fn draft_setting(
    id: &str,
    everywhere: &[Capability],
    tools: &[(&str, ToolPermission)],
) -> AgentDraft {
    AgentDraft {
        id: id.to_owned(),
        name: nonce(),
        role: nonce(),
        personality: None,
        function: Function::Research,
        instructions: String::new(),
        model: None,
        helper_models: vec![],
        capabilities: None,
        everywhere: everywhere.iter().copied().collect(),
        tool_permissions: tools.iter().map(|(t, p)| ((*t).to_owned(), *p)).collect(),
        routes: vec![],
        reviewers: vec![],
        skills: vec![],
        max_active: 1,
        effort: None,
        accepts_from: vec![],
        avatar: None,
        disabled: false,
    }
}

fn staffing(agent: &str, project: Id, capabilities: &[Capability]) -> Staffing {
    Staffing {
        agent: agent.to_owned(),
        project,
        capabilities: capabilities.iter().copied().collect(),
        tool_permissions: Default::default(),
        budget: ToolBudget::default(),
        daily_tokens: None,
        default: false,
    }
}

async fn project(gateway: &Gateway, root: &tempfile::TempDir) -> Id {
    let Reply::Project(project) = request(
        gateway,
        Command::CreateProject {
            name: nonce(),
            root: root.path().to_path_buf(),
            create: false,
        },
    )
    .await
    else {
        panic!("project created");
    };
    project.id
}

fn grant_of(gateway: &Gateway, conversation: Id) -> std::collections::BTreeSet<Capability> {
    gateway
        .snapshot()
        .unwrap()
        .threads
        .into_iter()
        .find(|t| t.id == conversation)
        .unwrap()
        .grant
        .capabilities
}

#[tokio::test]
async fn an_agent_holds_its_projects_grant_there_and_its_own_grant_everywhere() {
    let state = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let (first_root, second_root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let first = project(&gateway, &first_root).await;
    let second = project(&gateway, &second_root).await;
    let agent = format!("a{}", &nonce()[..12]);
    assert_eq!(
        request(
            &gateway,
            Command::SaveAgent {
                draft: draft(&agent, &[Capability::Network]),
                expected_digest: None,
            },
        )
        .await,
        Reply::Ok
    );

    // A project's staffing may not grant what acts beyond the project.
    let refused = request(
        &gateway,
        Command::SetStaffing {
            staffing: staffing(
                &agent,
                first,
                &[Capability::ReadWorkspace, Capability::Download],
            ),
            expected: None,
        },
    )
    .await;
    assert!(
        matches!(&refused, Reply::Error(e) if e.kind == ErrorKind::InvalidRequest),
        "{refused:?}"
    );
    assert!(gateway.snapshot().unwrap().staffing.is_empty());

    // Reading the first project comes from its staffing; the network from
    // the agent, on both projects alike.
    for (project, granted) in [(first, &[Capability::ReadWorkspace][..]), (second, &[][..])] {
        assert_eq!(
            request(
                &gateway,
                Command::SetStaffing {
                    staffing: staffing(&agent, project, granted),
                    expected: None,
                },
            )
            .await,
            Reply::Ok
        );
    }
    let start = |project| {
        let (gateway, agent) = (&gateway, agent.clone());
        async move {
            let Reply::Thread(conversation) = request(
                gateway,
                Command::StartAgentConversation {
                    project,
                    agent,
                    title: nonce(),
                },
            )
            .await
            else {
                panic!("agent conversation refused");
            };
            conversation.id
        }
    };
    let (on_first, on_second) = (start(first).await, start(second).await);
    assert_eq!(
        grant_of(&gateway, on_first),
        // Network carries Web (D-24).
        [
            Capability::ReadWorkspace,
            Capability::Network,
            Capability::Web,
            Capability::SpawnAgent
        ]
        .into()
    );
    // Every agent may start helpers without a grant (RUN-058).
    assert_eq!(
        grant_of(&gateway, on_second),
        [Capability::Network, Capability::Web, Capability::SpawnAgent].into()
    );

    // Taking the network off the agent takes it from every conversation
    // at once; what the first project's staffing grants stays.
    let Reply::Agent(current) = request(&gateway, Command::Agent { id: agent.clone() }).await
    else {
        panic!("no agent");
    };
    assert_eq!(
        request(
            &gateway,
            Command::SaveAgent {
                draft: draft(&agent, &[]),
                expected_digest: Some(current.digest),
            },
        )
        .await,
        Reply::Ok
    );
    assert_eq!(
        grant_of(&gateway, on_first),
        [Capability::ReadWorkspace, Capability::SpawnAgent].into()
    );
    assert_eq!(
        grant_of(&gateway, on_second),
        [Capability::SpawnAgent].into()
    );

    // A definition may not grant on itself what acts on one project.
    let Reply::Agent(current) = request(&gateway, Command::Agent { id: agent.clone() }).await
    else {
        panic!("no agent");
    };
    let refused = request(
        &gateway,
        Command::SaveAgent {
            draft: draft(&agent, &[Capability::ReadWorkspace]),
            expected_digest: Some(current.digest),
        },
    )
    .await;
    assert!(matches!(refused, Reply::Error(_)), "{refused:?}");
    assert_eq!(
        grant_of(&gateway, on_first),
        [Capability::ReadWorkspace, Capability::SpawnAgent].into()
    );

    // Granted on the agent again, the network waits for a run that starts:
    // a send refused at admission (no model is configured here) widens
    // nothing, even once a later change saves the conversation.
    let Reply::Agent(current) = request(&gateway, Command::Agent { id: agent.clone() }).await
    else {
        panic!("no agent");
    };
    assert_eq!(
        request(
            &gateway,
            Command::SaveAgent {
                draft: draft(&agent, &[Capability::Network]),
                expected_digest: Some(current.digest),
            },
        )
        .await,
        Reply::Ok
    );
    let refused = request(
        &gateway,
        Command::Send {
            thread: on_first,
            text: nonce(),
            attachments: vec![],
            images: vec![],
        },
    )
    .await;
    assert!(matches!(refused, Reply::Error(_)), "{refused:?}");
    assert_eq!(
        request(
            &gateway,
            Command::RenameThread {
                id: on_first,
                title: nonce(),
            },
        )
        .await,
        Reply::Ok
    );
    drop(gateway);
    let gateway = Gateway::open(state.path()).unwrap();
    assert_eq!(
        grant_of(&gateway, on_first),
        [Capability::ReadWorkspace, Capability::SpawnAgent].into()
    );
}
