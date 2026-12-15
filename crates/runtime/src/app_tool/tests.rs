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
    host.run(&ToolRequest {
        call: word(),
        name: name.into(),
        arguments: arguments.as_object().unwrap().clone(),
        approved: false,
    })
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

/// APP-021: a request may propose user-only values; it is checked against
/// the place and changes nothing.
#[test]
fn a_request_is_checked_and_changes_nothing() {
    let (_dir, gateway, host) = rig();
    let before = gateway.snapshot().unwrap().settings;
    let shown = call(
        &host,
        app::REQUEST,
        json!({
            "place": "settings.tools",
            "why": word(),
            "changes": [{"setting": "program_directories", "value": ["/opt/homebrew/bin"]}],
        }),
    )
    .unwrap();
    assert!(shown["shown"].as_str().unwrap().contains("Commands & git"));
    let vault = call(
        &host,
        app::REQUEST,
        json!({"place": "settings.security", "why": word(), "details": word()}),
    );
    assert!(vault.is_ok());
    assert_eq!(gateway.snapshot().unwrap().settings, before);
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
        let refused = call(&host, app::REQUEST, arguments.clone()).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::InvalidRequest, "{arguments}");
    }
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
