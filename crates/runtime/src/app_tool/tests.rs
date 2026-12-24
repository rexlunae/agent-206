use super::*;
use crate::gateway::Gateway;
use a206_core::{Command, ProviderConfig, Reply};
use a206_protocol::Request;

fn word() -> String {
    Id::new_v4().simple().to_string()
}
fn rig() -> (tempfile::TempDir, Gateway, AppHost) {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::open(dir.path()).unwrap();
    let host = AppHost::new(gateway.app_desk());
    (dir, gateway, host)
}
fn call(host: &AppHost, name: &str, arguments: Value) -> Result<Value, ErrorReport> {
    call_in(host, Id::new_v4(), name, arguments)
}
fn call_in(host: &AppHost, thread: Id, name: &str, arguments: Value) -> Result<Value, ErrorReport> {
    let scope = ToolScope {
        thread,
        workspace: None,
        capabilities: BTreeSet::new(),
        programs: vec![],
        folders: vec![],
        folder_expiries: vec![],
        agent: None,
        ticket: None,
    };
    host.run(
        &scope,
        &ToolRequest {
            call: word(),
            name: name.into(),
            arguments: arguments.as_object().unwrap().clone(),
            approved: false,
        },
    )
}

/// APP-010, AUTH-031: only `app_change` changes anything; it needs
/// ChangeSettings and declares side effects, so it asks until allowed. The
/// others only read and show, under ReadHarness.
#[test]
fn only_changing_needs_change_settings_and_asks() {
    for spec in AppHost::specs() {
        let changes = spec.name == app::CHANGE;
        assert_eq!(spec.side_effects, changes, "{}", spec.name);
        assert_eq!(
            spec.capabilities,
            BTreeSet::from([if changes {
                Capability::ChangeSettings
            } else {
                Capability::ReadHarness
            }]),
            "{}",
            spec.name
        );
        // The host sets nothing stricter, so a user's Allow holds; unset,
        // the side effects make it ask.
        assert_eq!(spec.permission, ToolPermission::Allow, "{}", spec.name);
        let thread = a206_core::Thread::new(word(), a206_core::Mode::Chat);
        assert_eq!(
            crate::tools::unset_permission(&spec, &thread, &[]),
            if changes {
                ToolPermission::Ask
            } else {
                ToolPermission::Allow
            },
            "{}",
            spec.name
        );
    }
    assert!(Capability::ChangeSettings.changes_things());
    assert!(!Capability::ChangeSettings.toward_project());
    // Granted only when the user chooses it, in no mode by default.
    for mode in [
        a206_core::Mode::Chat,
        a206_core::Mode::Operate,
        a206_core::Mode::Manage,
    ] {
        assert!(mode.ceiling().contains(&Capability::ChangeSettings));
    }
    for mode in a206_core::Mode::ALL {
        assert!(
            !mode
                .default_capabilities()
                .contains(&Capability::ChangeSettings)
        );
    }
}

#[test]
fn an_agent_changes_its_users_view_and_the_settings_are_saved() {
    let (_dir, gateway, host) = rig();
    let before = gateway.snapshot().unwrap().settings;
    let scheme = if before.theme_scheme == "dark" {
        "light"
    } else {
        "dark"
    };
    let changed = call(
        &host,
        app::CHANGE,
        json!({"setting": "theme_scheme", "value": scheme}),
    )
    .unwrap();
    assert_eq!(changed["value"], json!(scheme));
    let after = gateway.snapshot().unwrap().settings;
    assert_eq!(after.theme_scheme, scheme);
    assert_eq!(after.revision, before.revision + 1);
    // A value outside the setting's shape changes nothing.
    let refused = call(
        &host,
        app::CHANGE,
        json!({"setting": "theme_scheme", "value": word()}),
    )
    .unwrap_err();
    assert_eq!(refused.kind, ErrorKind::InvalidRequest);
    // Leaving out the value is refused; null clears what may be empty.
    let palette = a206_core::app::THEME_PALETTES[1];
    call(
        &host,
        app::CHANGE,
        json!({"setting": "theme_palette", "value": palette}),
    )
    .unwrap();
    let omitted = call(&host, app::CHANGE, json!({"setting": "theme_palette"})).unwrap_err();
    assert_eq!(omitted.kind, ErrorKind::InvalidRequest);
    let kept = gateway.snapshot().unwrap().settings;
    assert_eq!(kept.theme_palette.as_deref(), Some(palette));
    call(
        &host,
        app::CHANGE,
        json!({"setting": "theme_palette", "value": null}),
    )
    .unwrap();
    assert_eq!(gateway.snapshot().unwrap().settings.theme_palette, None);
}

/// APP-020, AUTH-004: settings that govern credentials, outside services or
/// agents are refused, and nothing changes.
#[test]
fn an_agent_cannot_change_what_only_the_user_changes() {
    let (_dir, gateway, host) = rig();
    let before = gateway.snapshot().unwrap().settings;
    for setting in Setting::ALL
        .into_iter()
        .filter(|s| s.guard() == Guard::User)
    {
        let refused = call(
            &host,
            app::CHANGE,
            json!({"setting": setting.name(), "value": []}),
        )
        .unwrap_err();
        assert_eq!(refused.kind, ErrorKind::PermissionDenied, "{setting:?}");
    }
    assert_eq!(gateway.snapshot().unwrap().settings, before);
}

async fn send(gateway: &Gateway, body: Command) -> Reply {
    gateway
        .request(Request {
            id: Id::new_v4(),
            body,
        })
        .await
        .body
}
async fn conversation(gateway: &Gateway) -> Id {
    match send(
        gateway,
        Command::CreateThread {
            title: word(),
            mode: a206_core::Mode::Chat,
        },
    )
    .await
    {
        Reply::Thread(thread) => thread.id,
        other => panic!("{other:?}"),
    }
}
fn requests(gateway: &Gateway, thread: Id) -> Vec<a206_core::app::AppRequest> {
    gateway
        .snapshot()
        .unwrap()
        .thread(thread)
        .unwrap()
        .app_requests
        .clone()
}
async fn settle(
    gateway: &Gateway,
    thread: Id,
    request: Id,
    settle: a206_core::app::Settle,
) -> Reply {
    send(
        gateway,
        Command::SettleAppRequest {
            thread,
            request,
            settle,
        },
    )
    .await
}

/// APP-021, APP-022: a request is checked, kept on its conversation and
/// changes nothing until the user settles it.
#[tokio::test]
async fn a_request_is_checked_kept_and_changes_nothing() {
    let (_dir, gateway, host) = rig();
    let thread = conversation(&gateway).await;
    let before = gateway.snapshot().unwrap().settings;
    let shown = call_in(
        &host,
        thread,
        app::REQUEST,
        json!({
            "place": "settings.tools",
            "why": word(),
            "changes": [{"setting": "program_directories", "value": ["/opt/homebrew/bin"]}],
        }),
    )
    .unwrap();
    assert!(shown["shown"].as_str().unwrap().contains("Commands & git"));
    let vault = call_in(
        &host,
        thread,
        app::REQUEST,
        json!({"place": "settings.security", "why": word(), "details": word()}),
    );
    assert!(vault.is_ok());
    assert_eq!(gateway.snapshot().unwrap().settings, before);
    let kept = requests(&gateway, thread);
    assert_eq!(kept.len(), 2);
    assert!(kept[0].request.applies());
    assert!(!kept[1].request.applies());
    // The agent reads what became of its requests at that place.
    let read = call_in(
        &host,
        thread,
        app::READ,
        json!({"place": "settings.security"}),
    )
    .unwrap();
    assert_eq!(read["your_requests"][0]["state"], json!("open"));
    let refusals = [
        // Neither changes nor details.
        json!({"place": "settings.security", "why": word()}),
        // A setting shown elsewhere.
        json!({"place": "settings.security", "why": word(), "changes": [{"setting": "messengers", "value": []}]}),
        // The same setting twice.
        json!({"place": "settings.appearance", "why": word(), "changes": [
            {"setting": "theme_scheme", "value": "dark"},
            {"setting": "theme_scheme", "value": "light"}]}),
        // An agent-guarded value outside its shape.
        json!({"place": "settings.appearance", "why": word(), "changes": [{"setting": "theme_scheme", "value": word()}]}),
        // No reason.
        json!({"place": "settings.security", "why": " ", "details": word()}),
        // An unknown argument.
        json!({"place": "settings.security", "why": word(), "details": word(), "approve": true}),
    ];
    for arguments in refusals {
        let refused = call_in(&host, thread, app::REQUEST, arguments.clone()).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::InvalidRequest, "{arguments}");
    }
    assert_eq!(requests(&gateway, thread).len(), 2);
    // At most eight wait at once.
    for _ in 2..app::MAX_OPEN_REQUESTS {
        call_in(
            &host,
            thread,
            app::REQUEST,
            json!({"place": "home", "why": word(), "details": word()}),
        )
        .unwrap();
    }
    let full = call_in(
        &host,
        thread,
        app::REQUEST,
        json!({"place": "home", "why": word(), "details": word()}),
    )
    .unwrap_err();
    assert_eq!(full.kind, ErrorKind::Conflict);
}

/// APP-023: the user applies what the gateway can apply, marks the rest
/// done or dismisses it; each request settles once.
#[tokio::test]
async fn the_user_settles_a_request() {
    use a206_core::app::{AppRequestState, Settle};
    let (_dir, gateway, host) = rig();
    let thread = conversation(&gateway).await;
    let before = gateway.snapshot().unwrap().settings;
    let rounds = before.default_tool_budget.rounds % 200 + 3;
    let scheme = if before.theme_scheme == "dark" {
        "light"
    } else {
        "dark"
    };
    call_in(
        &host,
        thread,
        app::REQUEST,
        json!({"place": "settings.general", "why": word(), "changes": [
            {"setting": "default_tool_budget", "value": {"rounds": rounds}}]}),
    )
    .unwrap();
    call_in(
        &host,
        thread,
        app::REQUEST,
        json!({"place": "settings.appearance", "why": word(), "changes": [
            {"setting": "theme_scheme", "value": scheme}]}),
    )
    .unwrap();
    call_in(
        &host,
        thread,
        app::REQUEST,
        json!({"place": "settings.messengers", "why": word(), "changes": [
            {"setting": "messengers", "value": []}]}),
    )
    .unwrap();
    let [budget, theme, messengers] = <[_; 3]>::try_from(requests(&gateway, thread)).unwrap();
    // Nothing is applied that the gateway cannot apply from a value.
    let refused = settle(&gateway, thread, messengers.id, Settle::Apply).await;
    assert!(
        matches!(refused, Reply::Error(ref e) if e.kind == ErrorKind::PermissionDenied),
        "{refused:?}"
    );
    assert_eq!(gateway.snapshot().unwrap().settings, before);

    assert_eq!(
        settle(&gateway, thread, budget.id, Settle::Apply).await,
        Reply::Ok
    );
    let after = gateway.snapshot().unwrap().settings;
    assert_eq!(after.default_tool_budget.rounds, rounds);
    assert_eq!(
        after.default_tool_budget.tool_calls,
        before.default_tool_budget.tool_calls
    );
    assert_eq!(
        settle(&gateway, thread, theme.id, Settle::Dismiss).await,
        Reply::Ok
    );
    assert_eq!(
        gateway.snapshot().unwrap().settings.theme_scheme,
        before.theme_scheme
    );
    assert_eq!(
        settle(&gateway, thread, messengers.id, Settle::Done).await,
        Reply::Ok
    );
    let states: Vec<_> = requests(&gateway, thread).iter().map(|r| r.state).collect();
    assert_eq!(
        states,
        [
            AppRequestState::Applied,
            AppRequestState::Dismissed,
            AppRequestState::Done
        ]
    );
    let again = settle(&gateway, thread, budget.id, Settle::Dismiss).await;
    assert!(
        matches!(again, Reply::Error(ref e) if e.kind == ErrorKind::Conflict),
        "{again:?}"
    );
    let unknown = settle(&gateway, thread, Id::new_v4(), Settle::Done).await;
    assert!(
        matches!(unknown, Reply::Error(ref e) if e.kind == ErrorKind::NotFound),
        "{unknown:?}"
    );
}

/// APP-023: a request that also asks for something in words is not
/// applied, since applying would settle what it leaves undone.
#[tokio::test]
async fn a_request_with_words_is_not_applied() {
    use a206_core::app::Settle;
    let (_dir, gateway, host) = rig();
    let thread = conversation(&gateway).await;
    let before = gateway.snapshot().unwrap().settings;
    call_in(
        &host,
        thread,
        app::REQUEST,
        json!({"place": "settings.general", "why": word(), "details": word(), "changes": [
            {"setting": "default_tool_budget", "value": {"rounds": before.default_tool_budget.rounds % 200 + 3}}]}),
    )
    .unwrap();
    let [both] = <[_; 1]>::try_from(requests(&gateway, thread)).unwrap();
    assert!(!both.request.applies());
    let refused = settle(&gateway, thread, both.id, Settle::Apply).await;
    assert!(
        matches!(refused, Reply::Error(ref e) if e.kind == ErrorKind::PermissionDenied),
        "{refused:?}"
    );
    assert_eq!(gateway.snapshot().unwrap().settings, before);
}

/// APP-022: the conversation keeps the requests settled most recently,
/// whenever they were made.
#[tokio::test]
async fn the_latest_settled_requests_are_kept() {
    use a206_core::app::{AppRequestState, Settle};
    let (_dir, gateway, host) = rig();
    let thread = conversation(&gateway).await;
    let ask = || json!({"place": "home", "why": word(), "details": word()});
    call_in(&host, thread, app::REQUEST, ask()).unwrap();
    let old = requests(&gateway, thread)[0].id;
    for _ in 0..app::MAX_SETTLED_REQUESTS {
        call_in(&host, thread, app::REQUEST, ask()).unwrap();
        let newest = requests(&gateway, thread).last().unwrap().id;
        assert_eq!(
            settle(&gateway, thread, newest, Settle::Dismiss).await,
            Reply::Ok
        );
    }
    assert_eq!(settle(&gateway, thread, old, Settle::Done).await, Reply::Ok);
    let kept = requests(&gateway, thread);
    assert_eq!(kept.len(), app::MAX_SETTLED_REQUESTS);
    let last = kept.last().unwrap();
    assert_eq!((last.id, last.state), (old, AppRequestState::Done));
}

#[test]
fn opening_names_a_place_that_exists() {
    let (dir, _gateway, host) = rig();
    assert!(
        call(
            &host,
            app::OPEN,
            json!({"place": "settings.security", "why": word()})
        )
        .is_ok()
    );
    let missing = call(
        &host,
        app::OPEN,
        json!({"place": "conversation", "id": Id::new_v4().to_string(), "why": word()}),
    )
    .unwrap_err();
    assert_eq!(missing.kind, ErrorKind::NotFound);
    for arguments in [
        json!({"place": "conversation", "why": word()}),
        json!({"place": "settings.security", "id": word(), "why": word()}),
        json!({"place": word(), "why": word()}),
        json!({"place": "agent", "id": "../etc", "why": word()}),
    ] {
        let refused = call(&host, app::OPEN, arguments.clone()).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::InvalidRequest, "{arguments}");
    }
    // A well-formed ID of an agent this gateway does not define.
    let absent = call(
        &host,
        app::OPEN,
        json!({"place": "agent", "id": word(), "why": word()}),
    )
    .unwrap_err();
    assert_eq!(absent.kind, ErrorKind::NotFound);
    // One it defines opens, staffed nowhere.
    let id = format!("a{}", &word()[..8]);
    crate::agents::save(
        &dir.path().join(a206_core::agents::DIRECTORY),
        a206_core::AgentDraft {
            id: id.clone(),
            name: word(),
            role: word(),
            personality: None,
            function: a206_core::Function::Operate,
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
        None,
    )
    .unwrap();
    assert!(
        call(
            &host,
            app::OPEN,
            json!({"place": "agent", "id": id, "why": word()})
        )
        .is_ok()
    );
}

/// APP-001, APP-002: every place is listed, and a settings place reads its
/// settings with credential names and who may change each.
#[tokio::test]
async fn reading_lists_places_and_settings() {
    let (_dir, gateway, host) = rig();
    let listed = call(&host, app::READ, json!({})).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), Place::ALL.len());
    let mut settings = gateway.snapshot().unwrap().settings;
    let credential = word();
    settings.providers.push(ProviderConfig {
        id: Id::new_v4(),
        label: word(),
        base_url: format!("https://{}.example", word()),
        credential: Some(credential.clone()),
        api: Default::default(),
        shared: false,
    });
    let reply = gateway
        .request(Request {
            id: Id::new_v4(),
            body: Command::SaveSettings(Box::new(settings)),
        })
        .await
        .body;
    assert!(matches!(reply, Reply::Ok | Reply::Snapshot(_)), "{reply:?}");
    let read = call(&host, app::READ, json!({"place": "settings.connections"})).unwrap();
    assert_eq!(read["only_the_user_changes_things_here"], json!(true));
    let providers = read["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["setting"] == json!("providers"))
        .unwrap();
    assert_eq!(providers["you_may_change"], json!(false));
    assert_eq!(providers["value"][0]["credential"], json!(credential));
    let appearance = call(&host, app::READ, json!({"place": "settings.appearance"})).unwrap();
    assert!(
        appearance["settings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["you_may_change"] == json!(true))
    );
}

/// APP-003: Activity reads the journal, Agents and an agent's page read the
/// definitions, and Files & git names the projects and the tools to use.
#[tokio::test]
async fn reading_covers_activity_agents_and_files() {
    let (_dir, gateway, host) = rig();
    let thread = conversation(&gateway).await;
    let activity = call(&host, app::READ, json!({"place": "activity"})).unwrap();
    assert!(
        activity["recent"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["event"]["ThreadCreated"]["id"] == json!(thread)),
        "{activity}"
    );
    let id = format!("a{}", &word()[..12]);
    let (name, role, personality) = (word(), word(), word());
    let draft = a206_core::agents::AgentDraft {
        id: id.clone(),
        name: name.clone(),
        role: role.clone(),
        personality: Some(personality.clone()),
        function: a206_core::agents::Function::Operate,
        instructions: word(),
        model: None,
        helper_models: vec![],
        effort: None,
        capabilities: None,
        everywhere: Default::default(),
        tool_permissions: Default::default(),
        routes: vec![],
        reviewers: vec![],
        skills: vec![],
        max_active: 1,
        accepts_from: vec![],
        avatar: None,
        disabled: false,
    };
    let saved = send(
        &gateway,
        Command::SaveAgent {
            draft,
            expected_digest: None,
        },
    )
    .await;
    assert!(!matches!(saved, Reply::Error(_)), "{saved:?}");
    let agents = call(&host, app::READ, json!({"place": "agents"})).unwrap();
    assert!(
        agents["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == json!(id) && a["name"] == json!(name)),
        "{agents}"
    );
    let agent = call(&host, app::READ, json!({"place": "agent", "id": id})).unwrap();
    assert_eq!(agent["agent"]["role"], json!(role));
    assert!(
        !agent["agent"]["most_it_may_hold"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // Its personality and instructions stay its own.
    assert!(!agent.to_string().contains(&personality));
    let files = call(&host, app::READ, json!({"place": "documents"})).unwrap();
    assert!(files["projects"].is_array() && files["see_also"].is_string());
}

/// Activity leaves out events scoped to an owner, such as another agent's
/// decision graphs.
#[test]
fn activity_leaves_out_owned_graphs() {
    assert!(!shown_to_agents(&a206_core::EventKind::GraphChanged {
        owner: a206_core::graphs::GraphOwner::Gateway,
        name: word(),
    }));
    assert!(shown_to_agents(&a206_core::EventKind::SettingsChanged));
}

/// An agent whose file cannot be used is read with why, without quoting
/// the file.
#[test]
fn an_unusable_agent_says_why_without_its_text() {
    let (dir, _gateway, host) = rig();
    let agents = dir.path().join(a206_core::agents::DIRECTORY);
    std::fs::create_dir_all(&agents).unwrap();
    let secret = word();
    std::fs::write(
        agents.join("broken.toml"),
        format!("name = \"x\"\npersonality = \"{secret}\"\nrole = [\n"),
    )
    .unwrap();
    let read = call(&host, app::READ, json!({"place": "agent", "id": "broken"})).unwrap();
    // A value of the wrong type is named by its type, never quoted.
    std::fs::write(
        agents.join("typed.toml"),
        format!("name = \"x\"\nrole = \"r\"\nfunction = \"{secret}\"\n"),
    )
    .unwrap();
    let typed = call(&host, app::READ, json!({"place": "agent", "id": "typed"})).unwrap();
    assert!(!typed.to_string().contains(&secret), "{typed}");
    let reasons = read["agent"]["unusable_because"].as_array().unwrap();
    // It says what is wrong, not only where.
    assert!(reasons.len() >= 2, "{read}");
    assert!(
        reasons
            .iter()
            .any(|r| r.as_str().unwrap().contains("array")),
        "{read}"
    );
    assert!(!read.to_string().contains(&secret), "{read}");
}
