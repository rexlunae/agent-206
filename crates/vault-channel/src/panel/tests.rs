use super::*;
use a206_core::Id;

fn word() -> String {
    Id::new_v4().simple().to_string()
}

fn meta() -> CredentialMeta {
    CredentialMeta {
        label: word(),
        kind: CredentialKind::ApiKey,
        policy: AccessPolicy::WithApproval,
        description: None,
        disabled: false,
        destinations: vec![],
    }
}

fn entry(level: AgentLevel, disabled: Option<EntryDisabler>) -> AgentEntry {
    AgentEntry { level, disabled }
}

#[test]
fn a_provider_takes_an_enabled_key_bound_to_its_exact_origin() {
    let origin = format!("https://{}.example.invalid", word());
    let key = CredentialMeta {
        destinations: vec![origin.clone()],
        ..meta()
    };
    assert!(is_key_for(&key, &origin));
    let with = |change: fn(&mut CredentialMeta)| {
        let mut key = key.clone();
        change(&mut key);
        is_key_for(&key, &origin)
    };
    assert!(with(|key| key.kind = CredentialKind::Token));
    assert!(!with(|key| key.disabled = true));
    assert!(!with(|key| key.kind = CredentialKind::SecureNote));
    assert!(!with(|key| key.destinations.clear()));
    assert!(!is_key_for(&key, &format!("{origin}:1")));
}

#[test]
fn pages_reject_unknown_schema_bad_order_and_fabricated_cursors() {
    let mut page = CredentialPage {
        version: CREDENTIALS_SCHEMA_VERSION,
        entries: vec![],
        next: None,
        total: 0,
        legacy_count: 0,
        origins: vec![],
    };
    assert!(page.valid());
    page.next = Some(word());
    assert!(!page.valid());
    page.next = None;
    page.version += 1;
    assert!(!page.valid());
    page.version = CREDENTIALS_SCHEMA_VERSION;
    let mut names = [word(), word()];
    names.sort();
    let [first, last] = names;
    page.total = 2;
    page.entries = vec![(last.clone(), meta()), (first.clone(), meta())];
    assert!(!page.valid());
    page.entries.reverse();
    assert!(page.valid());
    page.next = Some(first);
    assert!(!page.valid());
    page.next = Some(last);
    assert!(page.valid());
    // One origin for each entry, or none at all.
    page.origins = vec![CredentialOrigin::default()];
    assert!(!page.valid());
    page.origins.push(CredentialOrigin {
        owner: Some("coder".into()),
        stored_by: None,
    });
    assert!(page.valid());
    page.origins[1].stored_by = Some("Not An Agent".into());
    assert!(!page.valid());
}

#[test]
fn origins_name_the_owning_and_storing_agents_only() {
    let words = |owner: Option<&str>, stored_by: Option<&str>| {
        let [owner, stored_by] = [owner, stored_by].map(|agent| agent.map(str::to_owned));
        CredentialOrigin { owner, stored_by }.words()
    };
    assert_eq!(words(None, None), None);
    assert_eq!(words(Some("coder"), None).unwrap(), "Owned by agent coder.");
    let both = words(Some("coder"), Some("helper")).unwrap();
    assert!(both.contains("Owned by agent coder. Stored by agent helper"));
}

#[test]
fn policies_say_what_a_use_takes_and_quote_exact_identifiers() {
    let identifier = format!("  {}  ", word());
    for scoped in [AccessPolicy::SkillOnly, AccessPolicy::TriggerOnly] {
        assert!(policy_words(&scoped(vec![])).starts_with("Never"));
        let words = policy_words(&scoped(vec![identifier.clone()]));
        assert!(words.contains(&format!("{identifier:?}")), "{words}");
    }
    assert_eq!(policy_words(&AccessPolicy::Always), "Without asking");
}

#[test]
fn every_policy_round_trips_and_switching_keeps_each_draft() {
    let identifier = format!(" {} with spaces ", word());
    for policy in [
        AccessPolicy::Always,
        AccessPolicy::WithApproval,
        AccessPolicy::WithAuth,
        AccessPolicy::SkillOnly(vec![]),
        AccessPolicy::TriggerOnly(vec![]),
        AccessPolicy::SkillOnly(vec![identifier.clone()]),
        AccessPolicy::TriggerOnly(vec![identifier.clone()]),
    ] {
        let mut draft = PolicyDraft::new(policy.clone());
        assert_eq!(draft.policy(), policy);
        assert!(!draft.is_oversized());
        for kind in PolicyKind::ALL {
            let was = std::mem::replace(&mut draft.kind, kind);
            draft.kind = was;
        }
        assert_eq!(draft.policy(), policy);
    }
    let many = vec![word(); MAX_POLICY_SCOPES + 1];
    let draft = PolicyDraft::new(AccessPolicy::SkillOnly(many.clone()));
    assert!(draft.is_oversized());
    assert_eq!(draft.policy(), AccessPolicy::SkillOnly(many));
}

#[test]
fn agents_are_added_at_once_and_listed_ones_keep_their_entry() {
    let kept = entry(AgentLevel::Lend, Some(EntryDisabler::User));
    let mut draft = ListDraft::new(Some(word()), [("lead".to_owned(), kept.clone())].into());
    assert!(!draft.is_changed());
    let adding = ["lead", "coder", "tester"].map(str::to_owned);
    draft.add(adding.into(), AgentLevel::Lease);
    assert_eq!(draft.agents["lead"], kept);
    for agent in ["coder", "tester"] {
        assert_eq!(draft.agents[agent], entry(AgentLevel::Lease, None));
    }
    // Saving names the list read, so a change since is refused.
    assert!(draft.is_changed());
    assert_eq!((draft.read.len(), draft.agents.len()), (1, 3));
}

#[test]
fn changes_name_every_addition_level_switch_and_removal() {
    let read: AgentList = [
        ("a".to_owned(), entry(AgentLevel::Use, None)),
        ("b".to_owned(), entry(AgentLevel::Use, None)),
        ("c".to_owned(), entry(AgentLevel::Lend, None)),
    ]
    .into();
    let mut draft = ListDraft::new(None, read);
    draft.remove("b");
    draft.add(["d".to_owned()].into(), AgentLevel::Lease);
    draft.set_level("c", AgentLevel::Use);
    draft.switch("a");
    assert_eq!(
        list_changes(&draft.read, &draft.agents),
        [
            "Turn off a",
            "c: Use instead of Use and lend",
            "Add d (Lease only)",
            "Remove b",
        ]
    );
}

#[test]
fn a_paused_entry_switched_back_off_stays_the_managers_until_removed() {
    let reason = word();
    let pause = EntryDisabler::Manager {
        agent: "lead".into(),
        reason: reason.clone(),
    };
    let paused = entry(AgentLevel::Use, Some(pause.clone()));
    let state = entry_words(&paused);
    assert!(state.contains("lead") && state.contains(&reason), "{state}");
    let mut draft = ListDraft::new(None, [("tester".to_owned(), paused)].into());
    draft.switch("tester");
    assert_eq!(draft.agents["tester"].disabled, None);
    draft.switch("tester");
    assert_eq!(draft.agents["tester"].disabled, Some(pause));
    assert!(!draft.is_changed());
    // Removed and added again, it is a new entry the user turns off.
    draft.remove("tester");
    draft.add(["tester".to_owned()].into(), AgentLevel::Use);
    draft.switch("tester");
    assert_eq!(draft.agents["tester"].disabled, Some(EntryDisabler::User));
    assert_eq!(
        list_changes(&draft.read, &draft.agents),
        [format!(
            "tester: Turned off by you instead of Turned off by its manager lead: {reason}"
        )]
    );
}
