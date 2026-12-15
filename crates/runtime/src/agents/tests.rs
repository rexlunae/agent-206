use super::*;

fn source(id: &str, text: &str) -> Source {
    Source {
        id: id.into(),
        text: text.into(),
        digest: String::new(),
    }
}
fn nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
fn draft(id: &str) -> AgentDraft {
    AgentDraft {
        id: id.into(),
        name: nonce(),
        role: nonce(),
        personality: None,
        function: Function::Operate,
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
    }
}

#[test]
fn an_agent_reads_every_field_it_defines() {
    let (model, helper, skill, gateway) = (nonce(), nonce(), nonce(), nonce());
    let agent = parse(source(
        "books",
        &format!(
            r#"
name = " Bookkeeper "
role = " Keeps the ledger. Does not file taxes. "
personality = "Careful and plain-spoken."
function = "operate"
instructions = " Reconcile weekly. "
model = "{model}"
helper_models = [{{ model = "{helper}" }}]
capabilities = ["read_workspace", "use_secret"]
routes = ["auditor"]
reviewers = ["auditor"]
skills = ["{skill}"]
max_active = 3
accepts_from = ["{gateway}"]
avatar = "📒"
disabled = true
"#
        ),
    ))
    .unwrap();
    let d = &agent.definition;
    assert_eq!(
        (d.name.as_str(), d.function),
        ("Bookkeeper", Function::Operate)
    );
    assert_eq!(d.role, "Keeps the ledger. Does not file taxes.");
    assert_eq!(d.instructions, "Reconcile weekly.");
    assert_eq!(d.model.as_ref().unwrap().model, model);
    assert_eq!(d.helper_models[0].model, helper);
    assert_eq!(
        (d.routes.clone(), d.reviewers.clone()),
        (vec!["auditor".into()], vec!["auditor".into()])
    );
    assert_eq!(
        (d.skills.clone(), d.accepts_from.clone()),
        (vec![skill], vec![gateway])
    );
    assert_eq!((d.max_active, d.disabled), (3, true));
    assert_eq!(
        agent.ceiling(),
        [Capability::ReadWorkspace, Capability::UseSecret].into()
    );
    // An agent without `capabilities` may hold its function's ceiling.
    let plain = parse(source(
        "p",
        "name = \"a\"\nrole = \"b\"\nfunction = \"manage\"",
    ))
    .unwrap();
    assert_eq!(plain.ceiling(), Function::Manage.ceiling());
    assert_eq!(plain.definition.max_active, 1);
}

#[test]
fn an_agent_file_refuses_what_it_cannot_use() {
    let base = "name = \"a\"\nrole = \"b\"\nfunction = \"chat\"\n";
    let refused = |extra: &str| parse(source("me", &format!("{base}{extra}"))).unwrap_err();
    // Unknown keys are refused rather than ignored (AGT-002).
    assert!(matches!(
        refused("description = \"x\""),
        AgentError::Parse(_)
    ));
    assert!(matches!(
        parse(source("me", "name = \"a\"\nfunction = \"chat\"")).unwrap_err(),
        AgentError::Parse(_)
    ));
    assert!(matches!(
        parse(source(
            "me",
            "name = \"a\"\nrole = \" \"\nfunction = \"chat\""
        ))
        .unwrap_err(),
        AgentError::Role
    ));
    assert!(matches!(
        refused(&format!(
            "personality = \"{}\"",
            "x".repeat(MAX_PERSONALITY + 1)
        )),
        AgentError::Personality
    ));
    assert!(matches!(
        refused("capabilities = [\"execute\"]"),
        AgentError::AboveCeiling(Capability::Execute)
    ));
    // `everywhere` grants only what acts beyond a project (D-14), within
    // the function's ceiling and the agent's own capabilities.
    assert!(matches!(
        refused("everywhere = [\"read_workspace\"]"),
        AgentError::TowardProject(Capability::ReadWorkspace)
    ));
    assert!(matches!(
        refused("everywhere = [\"network\"]"),
        AgentError::AboveCeiling(Capability::Network)
    ));
    let research = "name = \"a\"\nrole = \"b\"\nfunction = \"research\"\n";
    assert!(matches!(
        parse(source(
            "me",
            &format!("{research}capabilities = [\"read_workspace\"]\neverywhere = [\"network\"]")
        ))
        .unwrap_err(),
        AgentError::AboveOwn(Capability::Network)
    ));
    let granted = parse(source(
        "me",
        &format!("{research}everywhere = [\"network\"]"),
    ))
    .unwrap();
    assert_eq!(granted.definition.everywhere, [Capability::Network].into());
    assert!(matches!(refused("routes = [\"me\"]"), AgentError::Itself));
    assert!(matches!(
        refused("reviewers = [\"Not An Id\"]"),
        AgentError::AgentId {
            field: "reviewers",
            ..
        }
    ));
    assert!(matches!(
        refused("routes = [\"x\", \"x\"]"),
        AgentError::Duplicate {
            field: "routes",
            ..
        }
    ));
    let many: Vec<String> = (0..=MAX_REVIEWERS).map(|i| format!("\"r{i}\"")).collect();
    assert!(matches!(
        refused(&format!("reviewers = [{}]", many.join(","))),
        AgentError::TooMany {
            field: "reviewers",
            ..
        }
    ));
    assert!(matches!(
        refused("skills = [\" \"]"),
        AgentError::ListedName { .. }
    ));
    assert!(matches!(refused("max_active = 0"), AgentError::MaxActive));
    assert!(matches!(refused("max_active = 17"), AgentError::MaxActive));
    assert!(matches!(refused("connection = \"x\""), AgentError::Model));
    assert!(matches!(
        refused("helper_models = [{ model = \" \" }]"),
        AgentError::Model
    ));
    // A misspelled key inside a helper model is refused too.
    assert!(matches!(
        refused("helper_models = [{ model = \"m\", conection = \"c\" }]"),
        AgentError::Parse(_)
    ));
    assert!(matches!(
        refused(&format!("model = \"{}\"", "m".repeat(MAX_MODEL_ID + 1))),
        AgentError::Model
    ));
    assert!(matches!(
        refused(&format!("avatar = \"{}\"", "x".repeat(MAX_AVATAR + 1))),
        AgentError::Avatar
    ));
    assert!(matches!(
        parse(source("Bad", base)).unwrap_err(),
        AgentError::File(ProfileError::Id)
    ));
}

#[test]
fn agents_are_saved_behind_the_digest_the_user_opened() {
    let state = tempfile::tempdir().unwrap();
    let dir = state.path().join(a206_core::agents::DIRECTORY);
    let created = save(&dir, draft("books"), None).unwrap();
    // A create never replaces an existing agent.
    assert!(matches!(
        save(&dir, draft("books"), None).unwrap_err(),
        AgentError::File(ProfileError::Conflict)
    ));
    // An update names the version it edits; a stale one conflicts.
    let mut edit = created.definition.clone();
    edit.disabled = true;
    let updated = save(&dir, edit.clone(), Some(&created.digest)).unwrap();
    assert!(find(&dir, "books").unwrap().definition.disabled);
    assert!(matches!(
        save(&dir, edit, Some(&created.digest)).unwrap_err(),
        AgentError::File(ProfileError::Conflict)
    ));
    // Saving reads back what it wrote.
    assert_eq!(load(&dir).unwrap().agents, [AgentSummary::from(&updated)]);
    // An invalid draft writes nothing.
    let mut bad = draft("other");
    bad.max_active = 0;
    assert!(matches!(
        save(&dir, bad, None).unwrap_err(),
        AgentError::MaxActive
    ));
    assert!(matches!(
        find(&dir, "other").unwrap_err(),
        AgentError::Unknown(_)
    ));

    // Deleting also needs the current digest.
    assert!(matches!(
        delete(&dir, "books", &created.digest).unwrap_err(),
        AgentError::File(ProfileError::Conflict)
    ));
    delete(&dir, "books", &updated.digest).unwrap();
    assert!(load(&dir).unwrap().agents.is_empty());
}

#[test]
fn one_unusable_agent_file_does_not_hide_the_rest() {
    let state = tempfile::tempdir().unwrap();
    let dir = state.path().join(a206_core::agents::DIRECTORY);
    save(&dir, draft("good"), None).unwrap();
    std::fs::write(dir.join("broken.toml"), "name = ").unwrap();
    let agents = load(&dir).unwrap();
    assert_eq!(agents.agents.len(), 1);
    assert_eq!(agents.problems.len(), 1);
    assert_eq!(agents.problems[0].file, "broken.toml");
    assert!(matches!(
        find(&dir, "broken").unwrap_err(),
        AgentError::Unusable(_, _)
    ));
    // A missing directory holds no agents.
    assert!(load(&state.path().join("none")).unwrap().agents.is_empty());
}

/// A draft named `id` with every field at its limit.
fn full(id: &str) -> AgentDraft {
    let name = |prefix: &str, i: usize, len: usize| {
        let base = format!("{prefix}{i}-");
        format!("{base}{}", "x".repeat(len - base.len()))
    };
    let mut full = draft(id);
    full.name = "n".repeat(MAX_NAME);
    full.role = "r".repeat(MAX_ROLE);
    full.personality = Some("p".repeat(MAX_PERSONALITY));
    full.instructions = "i".repeat(MAX_INSTRUCTIONS);
    full.model = Some(AgentModel {
        model: "m".repeat(MAX_MODEL_ID),
        connection: Some("c".repeat(MAX_LISTED_NAME)),
    });
    full.helper_models = (0..MAX_HELPER_MODELS)
        .map(|i| AgentModel {
            model: name("m", i, MAX_MODEL_ID),
            connection: Some("c".repeat(MAX_LISTED_NAME)),
        })
        .collect();
    full.routes = (0..MAX_ROUTES).map(|i| name("a", i, 64)).collect();
    full.reviewers = (0..MAX_REVIEWERS).map(|i| name("b", i, 64)).collect();
    full.skills = (0..MAX_SKILLS)
        .map(|i| name("s", i, MAX_LISTED_NAME))
        .collect();
    full.accepts_from = (0..MAX_ACCEPTS_FROM)
        .map(|i| name("g", i, MAX_LISTED_NAME))
        .collect();
    full.avatar = Some("v".repeat(MAX_AVATAR));
    full.effort = Some("e".repeat(MAX_EFFORT));
    full
}

#[test]
fn an_effort_goes_with_a_model() {
    let model = nonce();
    let agent = parse(source(
        "e",
        &format!("name = \"E\"\nrole = \"e\"\nfunction = \"chat\"\nmodel = \"{model}\"\neffort = \" high \"\n"),
    ))
    .unwrap();
    assert_eq!(agent.definition.effort.as_deref(), Some("high"));
    assert!(
        to_toml(agent.definition)
            .unwrap()
            .contains("effort = \"high\"")
    );
    // Without a model it is for nothing; past the limit it is no level.
    for text in [
        "name = \"E\"\nrole = \"e\"\nfunction = \"chat\"\neffort = \"high\"\n".to_owned(),
        format!(
            "name = \"E\"\nrole = \"e\"\nfunction = \"chat\"\nmodel = \"{model}\"\neffort = \"{}\"\n",
            "e".repeat(MAX_EFFORT + 1)
        ),
    ] {
        assert!(
            matches!(parse(source("e", &text)), Err(AgentError::Effort)),
            "{text}"
        );
    }
}

#[test]
fn an_agent_with_every_field_at_its_limit_round_trips() {
    let state = tempfile::tempdir().unwrap();
    let dir = state.path().join(a206_core::agents::DIRECTORY);
    let full = full("full");
    let saved = save(&dir, full.clone(), None).unwrap();
    assert_eq!(saved.definition, full);
    assert_eq!(find(&dir, "full").unwrap(), saved);
    delete(&dir, "full", &saved.digest).unwrap();
}

#[test]
fn the_largest_directory_lists_in_one_frame_and_each_agent_reads_in_one() {
    let state = tempfile::tempdir().unwrap();
    let dir = state.path().join(a206_core::agents::DIRECTORY);
    for i in 0..MAX_AGENTS {
        save(&dir, full(&format!("{}{i}", "a".repeat(60))), None).unwrap();
    }
    let listed = load(&dir).unwrap();
    assert_eq!(listed.agents.len(), MAX_AGENTS);
    a206_protocol::encode(&a206_core::Reply::Agents(listed.clone())).unwrap();
    for summary in &listed.agents {
        let agent = find(&dir, &summary.id).unwrap();
        assert_eq!(agent.digest, summary.digest);
        a206_protocol::encode(&a206_core::Reply::Agent(Box::new(agent))).unwrap();
    }
}
