use super::*;
use crate::tools::ToolHost;
use std::sync::atomic::{AtomicBool, Ordering};

fn key(provider: Id, model: &str) -> ModelKey {
    ModelKey {
        provider,
        model: model.into(),
    }
}
fn name() -> String {
    Id::new_v4().simple().to_string()
}
fn caller(model: Option<ModelKey>, subagent_models: &[ModelKey]) -> Caller {
    Caller {
        mode: Mode::Chat,
        model,
        subagent_models: subagent_models.iter().cloned().collect(),
        capabilities: Default::default(),
        ancestors: 0,
        team: None,
        agent: None,
        routes: vec![],
        may_spawn: true,
        has_parent: false,
    }
}

#[test]
fn models_resolve_only_within_the_permitted_set() {
    let (a, b) = (Id::new_v4(), Id::new_v4());
    let (own, other, shared) = (name(), name(), name());
    let permitted = [
        key(a, &own),
        key(a, &other),
        key(a, &shared),
        key(b, &shared),
    ];
    let with_own = caller(Some(key(a, &own)), &permitted);

    assert_eq!(choose_model(&with_own, None).unwrap(), key(a, &own));
    assert_eq!(
        choose_model(&with_own, Some(other.clone())).unwrap(),
        key(a, &other)
    );
    assert!(matches!(
        choose_model(&with_own, Some(shared.clone())),
        Err(DelegationToolError::AmbiguousModel(_))
    ));
    assert_eq!(
        choose_model(&with_own, Some(format!("{b}/{shared}"))).unwrap(),
        key(b, &shared)
    );
    assert!(matches!(
        choose_model(&with_own, Some(name())),
        Err(DelegationToolError::ModelDenied(_))
    ));
    // Without a permitted own model, the choice must be unambiguous.
    let elsewhere = caller(Some(key(b, &name())), &permitted);
    assert!(matches!(
        choose_model(&elsewhere, None),
        Err(DelegationToolError::ChooseModel)
    ));
    let single = caller(None, &[key(b, &other)]);
    assert_eq!(choose_model(&single, None).unwrap(), key(b, &other));
    assert!(matches!(
        choose_model(&caller(Some(key(a, &own)), &[]), None),
        Err(DelegationToolError::NoModels)
    ));

    let names = model_names(&permitted.iter().cloned().collect());
    assert_eq!(names[&key(a, &own)], own);
    assert_eq!(names[&key(b, &shared)], format!("{b}/{shared}"));
}

#[test]
fn a_title_is_required_and_says_what_the_helper_is_for() {
    let args = |title: Value| -> Map<String, Value> {
        json!({"task": "t", "title": title})
            .as_object()
            .unwrap()
            .clone()
    };
    assert_eq!(
        title(&args(json!("  Find the flaky test "))).unwrap(),
        "Find the flaky test"
    );
    assert!(matches!(
        title(&json!({"task": "t"}).as_object().unwrap().clone()),
        Err(DelegationToolError::Missing("title"))
    ));
    for bad in [json!(" "), json!("a\nb"), json!("é".repeat(TITLE))] {
        assert!(matches!(title(&args(bad)), Err(DelegationToolError::Title)));
    }
}

struct Flagged(Arc<AtomicBool>);
impl Drop for Flagged {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
impl ToolHost for Flagged {
    fn list<'a>(&'a self, _: &'a ToolScope) -> BoxFuture<'a, ToolListing> {
        Box::pin(async { ToolListing::default() })
    }
    fn call<'a>(
        &'a self,
        _: &'a ToolScope,
        _: ToolRequest,
    ) -> BoxFuture<'a, Result<ToolOutput, ErrorReport>> {
        Box::pin(async { Err(ErrorReport::new(ErrorKind::NotFound, "unused")) })
    }
}

#[test]
fn the_subagent_tools_do_not_keep_a_closed_gateway_alive() {
    let state = tempfile::tempdir().unwrap();
    let dropped = Arc::new(AtomicBool::new(false));
    let gateway = crate::gateway::Gateway::open(state.path())
        .unwrap()
        .with_tool_host(Arc::new(Flagged(dropped.clone())));
    let copy = gateway.clone();
    drop(gateway);
    assert!(!dropped.load(Ordering::SeqCst));
    drop(copy);
    assert!(
        dropped.load(Ordering::SeqCst),
        "tool hosts outlived the gateway"
    );
}

#[test]
fn a_coordinator_is_offered_its_recorded_members_even_without_their_files() {
    let member = a206_core::TeamMember {
        profile: name(),
        name: name(),
        description: Some(name()),
    };
    let mut coordinator = caller(None, &[key(Id::new_v4(), &name())]);
    coordinator.team = Some(Box::new(a206_core::ThreadTeam {
        id: name(),
        name: name(),
        digest: String::new(),
        instructions: String::new(),
        role: a206_core::TeamRole::Coordinator,
        coordinator: member.clone(),
        members: vec![member.clone()],
    }));
    let specs = DelegationHost::specs(&coordinator, &AgentProfiles::default());
    let spawn = specs.iter().find(|s| s.name == SPAWN).unwrap();
    let profile = &spawn.parameters["properties"]["profile"];
    assert_eq!(profile["enum"], json!([member.profile]));
    assert!(
        profile["description"]
            .as_str()
            .unwrap()
            .contains(&member.name)
    );
    assert_eq!(
        spawn.parameters["required"],
        json!(["task", "title", "profile"])
    );

    // Outside a team, the profile is optional and offered only when listed.
    let plain = caller(None, &[key(Id::new_v4(), &name())]);
    let specs = DelegationHost::specs(&plain, &AgentProfiles::default());
    let spawn = specs.iter().find(|s| s.name == SPAWN).unwrap();
    assert!(spawn.parameters["properties"].get("profile").is_none());
    assert_eq!(spawn.parameters["required"], json!(["task", "title"]));
}

#[test]
fn an_agents_helpers_are_offered_its_routes_not_profiles_or_modes() {
    let models = [key(Id::new_v4(), &name())];
    let mut agent = caller(None, &models);
    agent.agent = Some(name());
    agent.routes = vec![name(), name()];
    let profiles = AgentProfiles::default();
    let spawn = |caller: &Caller| {
        let specs = DelegationHost::specs(caller, &profiles);
        let spawn = specs.into_iter().find(|s| s.name == SPAWN).unwrap();
        spawn.parameters["properties"].clone()
    };
    let offered = spawn(&agent);
    assert!(offered.get("mode").is_none(), "{offered}");
    assert!(offered.get("profile").is_none(), "{offered}");
    assert_eq!(offered["agent"]["enum"], json!(agent.routes));
    // No routes, nothing to borrow.
    agent.routes.clear();
    assert!(spawn(&agent).get("agent").is_none());
    // A conversation of no agent still chooses a mode.
    let plain = spawn(&caller(None, &models));
    assert!(plain.get("mode").is_some() && plain.get("agent").is_none());
    // A team coordinator in an agent's run still gives work to members.
    let member = a206_core::TeamMember {
        profile: name(),
        name: name(),
        description: None,
    };
    agent.routes = vec![name()];
    agent.team = Some(Box::new(a206_core::ThreadTeam {
        id: name(),
        name: name(),
        digest: String::new(),
        instructions: String::new(),
        role: a206_core::TeamRole::Coordinator,
        coordinator: member.clone(),
        members: vec![member.clone()],
    }));
    let coordinating = spawn(&agent);
    assert_eq!(coordinating["profile"]["enum"], json!([member.profile]));
    assert!(coordinating.get("agent").is_none(), "{coordinating}");
}

#[tokio::test]
async fn helper_wait_and_active_limit_treat_cancelling_as_active() {
    let dir = tempfile::tempdir().unwrap();
    let gw = crate::gateway::Gateway::open(dir.path()).unwrap();
    let model = key(Id::new_v4(), &name());
    let (parent_id, child_id) = {
        let mut store = gw.store_for_test();
        let mut parent = a206_core::Thread::new("parent".into(), Mode::Chat);
        parent.subagent_models.insert(model.clone());
        let mut child = a206_core::Thread::new("helper".into(), Mode::Chat);
        child.parent = Some(parent.id);
        child.state = RunState::Cancelling;
        let ids = (parent.id, child.id);
        store.state.threads.push(parent);
        store.state.threads.push(child);
        store.persist(None).unwrap();
        ids
    };

    let host = DelegationHost::new(gw.delegator());
    let (_, children) = gw.delegator().family(parent_id).unwrap();
    assert_eq!(
        host.running(&children),
        1,
        "a Cancelling user-started helper must count toward active helpers"
    );

    let scope = ToolScope {
        thread: parent_id,
        workspace: None,
        capabilities: BTreeSet::new(),
        programs: vec![],
        folders: vec![],
        folder_expiries: vec![],
        agent: None,
        ticket: None,
    };

    // helper_send must reject a Cancelling helper as busy rather than starting a second run.
    let send_err = host
        .run(
            &scope,
            &ToolRequest {
                call: "c1".into(),
                name: SEND.into(),
                arguments: json!({"thread": child_id, "message": "next"})
                    .as_object()
                    .unwrap()
                    .clone(),
                approved: true,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(send_err.kind, ErrorKind::Conflict);

    // helper_wait must NOT return early while child stays Cancelling; if it settles
    // to Cancelled after a brief delay, helper_wait waits and reports "cancelled".
    let gw_bg = gw.clone();
    let settler = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        let mut store = gw_bg.store_for_test();
        store.thread_mut(child_id).unwrap().state = RunState::Cancelled;
        store.persist(None).unwrap();
    });
    let started = tokio::time::Instant::now();
    let waited = host
        .run(
            &scope,
            &ToolRequest {
                call: "c2".into(),
                name: WAIT.into(),
                arguments: json!({"thread": child_id, "seconds": 3})
                    .as_object()
                    .unwrap()
                    .clone(),
                approved: true,
            },
        )
        .await
        .unwrap();
    settler.await.unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "helper_wait returned before cancellation settled: {:?}",
        started.elapsed()
    );
    assert_eq!(waited["state"], json!("cancelled"));
    assert!(
        waited.get("waited_seconds").is_none(),
        "settled wait should not report timeout: {waited}"
    );
}
