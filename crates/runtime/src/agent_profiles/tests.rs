use super::*;
use a206_core::Id;

fn key() -> ModelKey {
    ModelKey {
        provider: Id::new_v4(),
        model: format!("model-{}", Id::new_v4()),
    }
}
fn provider(id: Id, label: &str) -> ProviderConfig {
    ProviderConfig {
        id,
        label: label.into(),
        base_url: String::new(),
        credential: None,
        api: Default::default(),
        shared: false,
    }
}
fn draft(id: &str, name: &str) -> AgentProfileDraft {
    AgentProfileDraft {
        id: id.into(),
        name: name.into(),
        description: None,
        mode: Some(Mode::Plan),
        model: None,
        connection: None,
        capabilities: Some([Capability::ReadWorkspace].into()),
        instructions: "Review safely.".into(),
    }
}

#[test]
fn a_profile_reads_its_fields_and_refuses_what_it_cannot_use() {
    let profile = parse(
        "reviewer",
        r#"
name = " Reviewer "
description = "Reads diffs"
mode = "review"
capabilities = ["read_workspace", "git_read"]
instructions = """
  Look for bugs.
"""
"#,
        "d".into(),
    )
    .unwrap();
    assert_eq!(profile.name, "Reviewer");
    assert_eq!(profile.mode, Some(Mode::Review));
    assert_eq!(profile.instructions, "Look for bugs.");
    assert_eq!(
        profile.capabilities,
        Some([Capability::ReadWorkspace, Capability::GitRead].into())
    );

    let refused = |id: &str, text: &str| parse(id, text, String::new()).unwrap_err();
    assert!(matches!(refused("Upper", "name = \"x\""), ProfileError::Id));
    assert!(matches!(refused("a", "name = \" \""), ProfileError::Name));
    assert!(matches!(
        refused("a", "name = \"x\"\ngrant = \"everything\""),
        ProfileError::Parse(_)
    ));
    assert!(matches!(
        refused("a", "name = \"x\"\ncapabilities = [\"root\"]"),
        ProfileError::Parse(_)
    ));
    assert!(matches!(
        refused("a", "name = \"x\"\nconnection = \"c\""),
        ProfileError::ConnectionWithoutModel
    ));
    let long = format!(
        "name = \"x\"\ninstructions = \"{}\"",
        "a".repeat(MAX_INSTRUCTIONS + 1)
    );
    assert!(matches!(refused("a", &long), ProfileError::Instructions));
}

#[test]
fn a_profile_only_narrows_and_names_a_model_only_among_permitted_ones() {
    let chosen = key();
    let other = key();
    let label = format!("connection-{}", Id::new_v4());
    let providers = [
        provider(chosen.provider, &label),
        provider(other.provider, "other"),
    ];
    let text = format!(
        "name = \"x\"\nmode = \"plan\"\nmodel = \"{}\"\ncapabilities = [\"read_workspace\"]",
        chosen.model
    );
    let profile = parse("x", &text, String::new()).unwrap();

    let permitted = BTreeSet::from([chosen.clone(), other.clone()]);
    assert_eq!(
        model(&profile, &permitted, &providers).unwrap(),
        Some(chosen.clone())
    );
    // A profile's model is never added: one the user did not permit is refused.
    assert!(matches!(
        model(&profile, &[other.clone()].into(), &providers),
        Err(ProfileError::ModelDenied { .. })
    ));
    // The same name on two connections needs `connection` to choose.
    let twin = ModelKey {
        provider: other.provider,
        model: chosen.model.clone(),
    };
    let both = BTreeSet::from([chosen.clone(), twin.clone()]);
    assert!(matches!(
        model(&profile, &both, &providers),
        Err(ProfileError::AmbiguousModel { .. })
    ));
    let pinned = parse(
        "x",
        &format!("{text}\nconnection = \"{label}\""),
        String::new(),
    )
    .unwrap();
    assert_eq!(
        model(&pinned, &both, &providers).unwrap(),
        Some(chosen.clone())
    );

    let asked = BTreeSet::from([Capability::ReadWorkspace, Capability::Execute]);
    for key in [&chosen, &twin] {
        assert!(matches!(
            admit(&profile, Mode::Plan, key, &both, &providers, asked.clone()),
            Err(ProfileError::AmbiguousModel { .. })
        ));
    }
    assert_eq!(
        admit(
            &profile,
            Mode::Plan,
            &chosen,
            &permitted,
            &providers,
            asked.clone()
        )
        .unwrap(),
        [Capability::ReadWorkspace].into()
    );
    assert!(matches!(
        admit(
            &profile,
            Mode::Code,
            &chosen,
            &permitted,
            &providers,
            asked.clone()
        ),
        Err(ProfileError::Mode { .. })
    ));
    assert!(matches!(
        admit(&profile, Mode::Plan, &other, &permitted, &providers, asked),
        Err(ProfileError::ModelMismatch { .. })
    ));
}

#[test]
fn excess_files_produce_one_bounded_problem_and_a_sendable_listing() {
    let dir = tempfile::tempdir().unwrap();
    for index in (0..200).rev() {
        std::fs::write(
            dir.path().join(format!("p{index:03}.toml")),
            "name = 'Profile'",
        )
        .unwrap();
    }
    let loaded = load(dir.path()).unwrap();
    assert_eq!(loaded.profiles.len(), 64);
    assert_eq!(loaded.problems.len(), 1);
    assert_eq!(loaded.profiles[0].id, "p000");
    assert_eq!(loaded.profiles.last().unwrap().id, "p063");
    assert!(a206_protocol::encode(&a206_core::Reply::AgentProfiles(loaded)).is_ok());
}

#[test]
fn a_directory_lists_usable_profiles_beside_the_files_it_could_not_use() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        load(&dir.path().join("missing")).unwrap(),
        AgentProfiles::default()
    );
    std::fs::write(dir.path().join("b.toml"), "name = \"B\"").unwrap();
    std::fs::write(dir.path().join("a.toml"), "name = \"A\"").unwrap();
    std::fs::write(dir.path().join("broken.toml"), "name = ").unwrap();
    std::fs::write(dir.path().join("notes.md"), "ignored").unwrap();
    std::fs::write(
        dir.path().join("big.toml"),
        "#".repeat(MAX_FILE as usize + 1),
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("dir.toml")).unwrap();
    let loaded = load(dir.path()).unwrap();
    let ids: Vec<_> = loaded.profiles.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    let problems: Vec<_> = loaded.problems.iter().map(|p| p.file.as_str()).collect();
    assert_eq!(problems, ["big.toml", "broken.toml", "dir.toml"]);
    assert!(
        loaded
            .problems
            .iter()
            .all(|p| p.error.kind == ErrorKind::InvalidRequest)
    );
    assert_eq!(loaded.profiles[0].digest.len(), 64);

    assert_eq!(find(dir.path(), "a").unwrap().name, "A");
    assert!(matches!(
        find(dir.path(), "zzz"),
        Err(ProfileError::Unknown(_))
    ));
    assert!(matches!(
        find(dir.path(), "../a"),
        Err(ProfileError::Unknown(_))
    ));
    assert!(matches!(
        find(dir.path(), "broken"),
        Err(ProfileError::Unusable(_, _))
    ));
}

#[test]
fn profile_saves_create_and_update_only_the_reviewed_file() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("agent-profiles");
    let created = save(&dir, draft("reviewer", "Reviewer"), None).unwrap();
    assert_eq!(find(&dir, "reviewer").unwrap(), created);

    let updated = save(
        &dir,
        draft("reviewer", "Careful reviewer"),
        Some(&created.digest),
    )
    .unwrap();
    assert_eq!(updated.name, "Careful reviewer");
    assert_ne!(updated.digest, created.digest);
    assert!(matches!(
        save(&dir, draft("reviewer", "Overwritten"), None),
        Err(ProfileError::Conflict)
    ));
    assert!(matches!(
        save(&dir, draft("reviewer", "Stale edit"), Some(&created.digest)),
        Err(ProfileError::Conflict)
    ));
    assert_eq!(
        std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| { entry.unwrap().file_name().to_string_lossy().into_owned() })
            .collect::<Vec<_>>(),
        ["reviewer.toml".to_owned()]
    );
    assert_eq!(find(&dir, "reviewer").unwrap(), updated);
}

#[test]
fn concurrent_profile_updates_cannot_both_replace_the_reviewed_version() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("agent-profiles");
    let original = save(&dir, draft("reviewer", "Reviewer"), None).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let workers = ["First edit", "Second edit"].map(|name| {
        let dir = dir.clone();
        let digest = original.digest.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            save(&dir, draft("reviewer", name), Some(&digest))
        })
    });
    barrier.wait();
    let results = workers.map(|worker| worker.join().unwrap());
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(ProfileError::Conflict)))
            .count(),
        1
    );
    assert!(matches!(
        find(&dir, "reviewer").unwrap().name.as_str(),
        "First edit" | "Second edit"
    ));
}

#[test]
fn profile_saves_validate_before_writing_and_respect_the_directory_limit() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("agent-profiles");
    assert!(matches!(
        save(&dir, draft("Upper", "Invalid"), None),
        Err(ProfileError::Id)
    ));
    let mut invalid = draft("reviewer", "Invalid");
    invalid.instructions = "x".repeat(MAX_INSTRUCTIONS + 1);
    assert!(matches!(
        save(&dir, invalid, None),
        Err(ProfileError::Instructions)
    ));
    let mut invalid = draft("reviewer", "Invalid");
    invalid.connection = Some("unpaired".into());
    assert!(matches!(
        save(&dir, invalid, None),
        Err(ProfileError::ConnectionWithoutModel)
    ));
    assert!(matches!(
        write_file(
            &dir,
            "large",
            &vec![0; MAX_FILE as usize + 1],
            None,
            MAX_FILE,
            MAX_PROFILES
        ),
        Err(ProfileError::TooLarge { .. })
    ));
    assert!(!dir.exists());

    write_file(&dir, "first", b"first", None, MAX_FILE, 1).unwrap();
    assert!(matches!(
        write_file(&dir, "second", b"second", None, MAX_FILE, 1),
        Err(ProfileError::TooMany { limit: 1 })
    ));
}

#[cfg(unix)]
#[test]
fn profile_saves_refuse_a_symlinked_directory() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let dir = root.path().join("agent-profiles");
    std::os::unix::fs::symlink(outside.path(), &dir).unwrap();
    assert!(matches!(
        save(&dir, draft("reviewer", "Reviewer"), None),
        Err(ProfileError::NotDirectory)
    ));
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}
