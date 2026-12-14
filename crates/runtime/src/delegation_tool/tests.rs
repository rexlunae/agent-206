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
