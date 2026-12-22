//! Revoking Workspace Trust (AUTH-039) while a native run is in progress
//! withdraws the project's instruction files from the rounds that follow,
//! against a scripted provider. Every identifier and text is generated at
//! runtime.
mod support;

use a206_core::*;
use a206_runtime::gateway::Gateway;
use serde_json::json;
use support::*;

#[tokio::test]
async fn revoking_trust_mid_run_withdraws_project_instructions_from_the_next_round() {
    let api = ProviderApi::OpenAi;
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let marker = nonce();
    std::fs::write(workspace.path().join("AGENTS.md"), &marker).unwrap();
    let gateway = Gateway::open(state.path()).unwrap();
    let (model, mut requests) = connect(&gateway, api).await;

    let Reply::Project(project) = request(
        &gateway,
        Command::CreateProject {
            name: nonce(),
            root: workspace.path().to_path_buf(),
            create: false,
        },
    )
    .await
    else {
        panic!("project created");
    };
    let thread = project.manager;
    let configured = request(
        &gateway,
        Command::ConfigureThread {
            id: thread,
            mode: Mode::Code,
            model: Some(model.clone()),
            subagent_models: [model].into(),
        },
    )
    .await;
    assert!(matches!(configured, Reply::Thread(_)), "{configured:?}");
    assert_eq!(
        request(
            &gateway,
            Command::SetBackend {
                thread,
                backend: CodingBackend::Native,
                capabilities: [Capability::ReadWorkspace].into(),
            },
        )
        .await,
        Reply::Ok
    );
    let trust = |trusted| {
        request(
            &gateway,
            Command::SetWorkspaceTrust {
                path: project.root.clone(),
                trusted,
                note: None,
            },
        )
    };
    assert_eq!(trust(true).await, Reply::Ok);

    let run = send(&gateway, thread);
    let first = next_request(&mut requests).await;
    assert!(
        system_of(api, &first.body).contains(&marker),
        "a trusted workspace's instructions are sent"
    );
    // Trust is revoked while the first round streams; the model's tool call
    // then keeps the run going into a second round that starts after it.
    assert_eq!(trust(false).await, Reply::Ok);
    let call = Call::new("plan_update", json!({ "steps": [] }));
    first
        .respond(calls_response(api, std::slice::from_ref(&call), &nonce()))
        .await;
    let second = next_request(&mut requests).await;
    assert!(
        !system_of(api, &second.body).contains(&marker),
        "revoked trust must withdraw cached project instructions"
    );
    second.respond(text_response(api, &nonce())).await;
    let finished = finished(run).await;
    assert!(finished.instructions.is_empty());
}
