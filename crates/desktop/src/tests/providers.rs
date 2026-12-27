//! Providers: what is saved when one is added, changed or taken away, and
//! what follows from it.
use super::{Driver, answering, open, words};
use crate::places::{Place, Section};
use crate::sample::Sample;
use a206_core::acp_agents::ACP_AGENT_PRESETS;
use a206_core::web_search::SearchApi;
use a206_core::{CodingBackend, Command, ProviderPreset, Reply, Settings, Thread};
use gpui_kit::TestAppContext;

const PROVIDERS: Place = Place::Settings(Section::Connections);

/// The page on a gateway that takes every change of the settings.
fn providers(mut sample: Sample, cx: &mut TestAppContext) -> Driver<'_> {
    answering(&mut sample, |command| {
        matches!(command, Command::SaveSettings(_)).then_some(Reply::Ok)
    });
    open(sample, PROVIDERS, cx)
}

impl Driver<'_> {
    /// The settings saved since the last call, taken on as the gateway does.
    fn saved(&mut self) -> Settings {
        match self.sent_once() {
            Command::SaveSettings(settings) => {
                self.snapshot(|snapshot| snapshot.settings = (*settings).clone());
                *settings
            }
            other => panic!("{other:?}"),
        }
    }
}

#[gpui_kit::test]
fn a_provider_starts_from_a_preset_and_its_models_are_read(cx: &mut TestAppContext) {
    let preset = ProviderPreset::builtins()
        .into_iter()
        .find(|preset| preset.name == "OpenRouter")
        .unwrap();
    let mut driver = providers(Sample::new(), cx);
    driver.click("Add a provider…");
    driver.click("Service");
    driver.click("menu:OpenRouter");
    driver.click("Add");
    let mut sent = driver.sent();
    let Command::SaveSettings(settings) = sent.remove(0) else {
        panic!("the provider is saved first");
    };
    let added = settings.providers.last().unwrap();
    assert_eq!(
        (&added.label, &added.base_url, added.api, &added.credential),
        (&preset.name, &preset.base_url, preset.api, &None)
    );
    let id = added.id;
    driver.snapshot(|snapshot| snapshot.settings = *settings);
    sent.extend(driver.sent());
    assert_eq!(sent, [Command::RefreshCatalog { provider: id }]);
    driver.settle();
    assert!(driver.shows("Read again"), "its models are shown next");
}

#[gpui_kit::test]
fn a_key_added_from_the_form_is_the_one_it_uses(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let vault = sample.vault.clone();
    // It knows who the user is.
    vault.borrow_mut().status.step_up_active = true;
    let mut driver = providers(sample, cx);
    driver.click("provider:Work account");
    driver.click("Edit…");
    driver.settle();
    driver.click("Key");
    driver.click("menu:Add a key…");
    driver.settle();
    // Its name and where it goes come from the provider.
    driver.paste(&words());
    driver.click("Add");
    driver.settle();
    // The provider has a key of that name already.
    let name = "work-account-2".to_owned();
    assert!(vault.borrow().meta(&name).is_some());
    driver.click("Save");
    let sent = driver.sent();
    let [
        Command::SaveSettings(settings),
        Command::RefreshCatalog { provider },
    ] = &sent[..]
    else {
        panic!("{sent:?}");
    };
    let saved = &settings.providers[1];
    assert_eq!((saved.id, &saved.credential), (*provider, &Some(name)));
}

#[gpui_kit::test]
fn a_provider_changed_elsewhere_is_not_overwritten(cx: &mut TestAppContext) {
    let mut driver = providers(Sample::new(), cx);
    driver.click("provider:Work account");
    driver.click("Edit…");
    driver.settle();
    let elsewhere = words();
    let label = elsewhere.clone();
    driver.snapshot(|snapshot| snapshot.settings.providers[1].label = label);
    driver.click("Name");
    driver.paste(&words());
    driver.click("Save");
    assert_eq!(driver.sent(), [], "the form says why instead");
    assert!(driver.shows("Save"));
}

#[gpui_kit::test]
fn a_model_starts_a_conversation(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let key = sample.snapshot.catalogs[1].models[0].key.clone();
    let label: &'static str = format!("more:{}", key.model).leak();
    let mut thread: Thread = sample.snapshot.threads[0].clone();
    thread.id = a206_core::Id::new_v4();
    let id = thread.id;
    answering(&mut sample, move |command| {
        matches!(command, Command::CreateThread { .. })
            .then(|| Reply::Thread(Box::new(thread.clone())))
    });
    let mut driver = open(sample, PROVIDERS, cx);
    driver.click("provider:Work account");
    driver.click(label);
    driver.click("menu:Start a chat with it");
    let sent = driver.sent();
    assert!(
        matches!(&sent[..], [Command::CreateThread { .. }, Command::ConfigureThread { id: asked, model, .. }, ..]
            if *asked == id && *model == Some(key)),
        "{sent:?}"
    );
}

#[gpui_kit::test]
fn a_removed_provider_takes_its_details_with_it(cx: &mut TestAppContext) {
    let mut driver = providers(Sample::new(), cx);
    driver.click("provider:Work account");
    driver.click("Remove…");
    driver.confirm();
    let settings = driver.saved();
    assert_eq!(settings.providers.len(), 1);
    driver.settle();
    assert!(!driver.shows("Read again"));
}

#[gpui_kit::test]
fn presets_are_turned_off_changed_and_restored(cx: &mut TestAppContext) {
    let mut driver = providers(Sample::new(), cx);
    driver.click("Presets…");
    driver.click("Offer Anthropic");
    let presets = driver.saved().provider_presets;
    assert!(presets.effective().iter().all(|p| p.id != "anthropic"));

    driver.click("more:Anthropic");
    driver.click("menu:Edit…");
    driver.settle();
    driver.click("Note");
    driver.paste(&words());
    driver.click("Save");
    let presets = driver.saved().provider_presets;
    assert_eq!(presets.entries.len(), 1);
    assert_eq!(presets.entries[0].id, "anthropic");
    assert!(
        presets.effective().iter().any(|p| p.id == "anthropic"),
        "one that was changed is offered"
    );
    driver.settle();

    driver.click("more:Anthropic");
    driver.click("menu:Restore the original");
    assert_eq!(driver.saved().provider_presets.entries, []);
}

#[gpui_kit::test]
fn a_new_preset_needs_a_name_of_its_own(cx: &mut TestAppContext) {
    let mut driver = providers(Sample::new(), cx);
    driver.click("Presets…");
    driver.click("New preset…");
    driver.settle();
    driver.click("Name");
    driver.paste("Anthropic");
    driver.click("Save");
    assert_eq!(driver.sent(), []);
    let more = words();
    driver.paste(&more);
    driver.click("Save");
    let presets = driver.saved().provider_presets;
    assert_eq!(presets.entries[0].id, format!("anthropic{more}"));
}

#[gpui_kit::test]
fn a_search_service_that_needs_no_key_is_added_without_one(cx: &mut TestAppContext) {
    let keyless = SearchApi::ALL.into_iter().find(|api| !api.needs_key());
    let keyless = keyless.unwrap();
    let mut driver = providers(Sample::new(), cx);
    driver.click("Add a service…");
    driver.click("Service");
    driver.click(format!("menu:{}", keyless.label()).leak());
    driver.click("Address");
    driver.press("secondary-a");
    driver.paste("https://search.example.com");
    driver.click("Add");
    let settings = driver.saved();
    let added = settings.search_services.last().unwrap();
    assert_eq!(
        (added.api, added.label.as_str(), added.credential.as_str()),
        (keyless, keyless.label(), "")
    );
    assert_eq!(settings.search_services.len(), 2, "beside the other one");
}

#[gpui_kit::test]
fn a_coding_agent_says_how_to_sign_in_once_it_is_set_up(cx: &mut TestAppContext) {
    let preset = &ACP_AGENT_PRESETS[2];
    let mut driver = providers(Sample::new(), cx);
    driver.click("Set up an agent…");
    driver.click(format!("menu:{}", preset.label).leak());
    driver.settle();
    let folder = format!("/opt/{}", words());
    let program = format!("{folder}/{}", preset.program);
    driver.click("Program");
    driver.press("secondary-a");
    driver.paste(&program);
    driver.click("Folder it is installed in");
    driver.press("secondary-a");
    driver.paste(&folder);
    driver.click("Script");
    driver.press("secondary-a");
    driver.press("backspace");
    driver.click("Set up");
    let settings = driver.saved();
    let added = settings.backends.last().unwrap();
    assert_eq!(added.kind, CodingBackend::Acp);
    assert_eq!(
        (&added.executable, &added.runtime_root),
        (&program, &folder)
    );
    assert_eq!(added.agent, Some(preset.agent()));
    assert_eq!(settings.backends.len(), 2, "beside the other one");
    driver.settle();
    // After setup, the in-app sign-in dialog opens ready to sign in and offers
    // the selectable CLI fallback command.
    assert!(driver.shows("Sign in now"));
    if !driver.shows("Copy") {
        driver.click("Run in terminal instead");
        driver.settle();
    }
    assert!(
        driver.shows("Command"),
        "terminal fallback command must render in a selectable field"
    );
    driver.click("Copy");
    let copied = driver.cx.read_from_clipboard().unwrap().text().unwrap();
    let folder = crate::sample::gateways::DATA_DIR;
    let command = format!("agent206 --data-dir '{folder}' backend login {}", preset.id);
    assert_eq!(copied, command);
    assert!(driver.shows("Copied"));
}

#[gpui_kit::test]
fn an_agent_of_ones_own_gets_an_id_no_other_has(cx: &mut TestAppContext) {
    let known = &ACP_AGENT_PRESETS[0];
    let mut driver = providers(Sample::new(), cx);
    driver.click("Set up an agent…");
    driver.click("menu:Another ACP agent…");
    driver.settle();
    for label in ["Program", "Folder it is installed in"] {
        driver.click(label);
        driver.paste("/opt/agent");
    }
    driver.click("Name");
    driver.paste(known.label);
    driver.click("Set up");
    assert_eq!(driver.sent(), [], "that one is set up already");
    let more = &words()[..8];
    driver.paste(more);
    driver.click("Websites it may reach");
    driver.paste("api.example.com\n.example.org");
    driver.click("Set up");
    let settings = driver.saved();
    let added = settings.backends.last().unwrap().agent.as_ref().unwrap();
    assert_eq!(added.id, format!("{}{more}", known.id));
    assert_eq!(added.hosts, ["api.example.com", ".example.org"]);
    assert_eq!(added.validate(), Ok(()));
}

#[gpui_kit::test]
fn a_coding_agent_form_prefills_detected_paths_from_the_gateway(cx: &mut TestAppContext) {
    let preset = &ACP_AGENT_PRESETS[2];
    let folder = format!("/opt/{}", words());
    let node = format!("{folder}/bin/node");
    let script = format!("{folder}/lib/node_modules/@google/gemini-cli/dist/index.js");
    let mut sample = Sample::new();
    {
        let (node, folder, script) = (node.clone(), folder.clone(), script.clone());
        let expected_id = preset.id;
        answering(&mut sample, move |command| match command {
            Command::DetectCodingAgent {
                kind: CodingBackend::Acp,
                agent: Some(id),
            } if id == expected_id => {
                Some(Reply::DetectedCodingAgent(a206_core::DetectedCodingAgent {
                    executable: Some(node.clone()),
                    runtime_root: Some(folder.clone()),
                    adapter_script: Some(script.clone()),
                    note: None,
                }))
            }
            _ => None,
        });
    }
    let mut driver = providers(sample, cx);
    driver.click("Set up an agent…");
    driver.click(format!("menu:{}", preset.label).leak());
    driver.settle();
    driver.click("Set up");
    let settings = driver.saved();
    let added = settings.backends.last().unwrap();
    assert_eq!(added.kind, CodingBackend::Acp);
    assert_eq!(
        (
            &added.executable,
            &added.runtime_root,
            added.adapter_script.as_deref()
        ),
        (&node, &folder, Some(script.as_str()))
    );
}

#[gpui_kit::test]
fn a_coding_agent_preset_does_not_prefill_missing_paths_and_verifies_local_files(
    cx: &mut TestAppContext,
) {
    // When DetectCodingAgent finds nothing on the gateway host, the form must
    // NOT pre-fill guessed non-existent paths that would silently fail later.
    let antigravity = ACP_AGENT_PRESETS
        .iter()
        .find(|p| p.id == "antigravity")
        .unwrap();
    let mut sample = Sample::new();
    answering(&mut sample, |command| match command {
        Command::DetectCodingAgent { .. } => {
            Some(Reply::DetectedCodingAgent(a206_core::DetectedCodingAgent {
                executable: None,
                runtime_root: None,
                adapter_script: None,
                note: None,
            }))
        }
        _ => None,
    });
    let mut driver = providers(sample, cx);
    driver.click("Set up an agent…");
    driver.click(format!("menu:{}", antigravity.label).leak());
    driver.settle();
    assert!(
        driver.shows("Choose file…"),
        "Program field must have a file picker button"
    );
    assert!(
        driver.shows("Choose folder…"),
        "Folder field must have a directory picker button"
    );
    assert!(
        driver.shows("Choose script…"),
        "Script field must have a file picker button"
    );
    // Without verified paths, clicking Set up must not save anything.
    driver.click("Set up");
    assert_eq!(
        driver.sent(),
        [],
        "unverified non-existent preset defaults must not be saveable"
    );

    // On a local gateway, typing a non-existent path refuses to save, while an
    // existing executable inside an existing folder saves cleanly.
    let dir = std::env::temp_dir().join(format!("a206-local-agent-{}", words()));
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("agy");
    std::fs::write(&exe, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut local_sample = Sample::new();
    answering(&mut local_sample, |command| match command {
        Command::DetectCodingAgent { .. } => {
            Some(Reply::DetectedCodingAgent(a206_core::DetectedCodingAgent {
                executable: None,
                runtime_root: None,
                adapter_script: None,
                note: None,
            }))
        }
        _ => None,
    });
    let mut local_driver = providers(local_sample, cx);
    local_driver.gateway.update(local_driver.cx, |gw, cx| {
        gw.local = true;
        cx.notify();
    });
    local_driver.draw();
    local_driver.click("Set up an agent…");
    local_driver.click(format!("menu:{}", antigravity.label).leak());
    local_driver.settle();

    let missing_exe = bin.join("does-not-exist").display().to_string();
    let dir_str = dir.display().to_string();
    local_driver.click("Program");
    local_driver.paste(&missing_exe);
    local_driver.click("Folder it is installed in");
    local_driver.paste(&dir_str);
    local_driver.click("Set up");
    assert_eq!(
        local_driver.sent(),
        [],
        "non-existent executable on a local gateway must not save"
    );

    let exe_str = exe.display().to_string();
    local_driver.click("Program");
    local_driver.press("secondary-a");
    local_driver.paste(&exe_str);
    local_driver.click("Set up");
    let settings = local_driver.saved();
    let added = settings.backends.last().unwrap();
    assert_eq!(added.executable, exe_str);
    assert_eq!(added.runtime_root, dir_str);
    assert_eq!(added.agent, Some(antigravity.agent()));
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui_kit::test]
fn codex_preset_accepts_detected_paths_with_file_and_folder_pickers(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    // Pre-configure the ACP Codex preset so "menu:Codex" unambiguously opens
    // the provider-backed CodingBackend::Codex form.
    let acp_codex = &ACP_AGENT_PRESETS[1];
    sample
        .snapshot
        .settings
        .backends
        .push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: "/opt/codex-acp/bin/codex-acp".to_owned(),
            runtime_root: "/opt/codex-acp".to_owned(),
            adapter_script: None,
            program_directories: false,
            agent: Some(acp_codex.agent()),
        });
    answering(&mut sample, |command| match command {
        Command::DetectCodingAgent {
            kind: CodingBackend::Codex,
            agent: None,
        } => Some(Reply::DetectedCodingAgent(a206_core::DetectedCodingAgent {
            executable: Some("/opt/codex/bin/codex".to_owned()),
            runtime_root: Some("/opt/codex".to_owned()),
            adapter_script: None,
            note: None,
        })),
        _ => None,
    });
    let mut driver = providers(sample, cx);
    driver.click("Set up an agent…");
    driver.click("menu:Codex");
    driver.settle();
    assert!(driver.shows("Choose file…"));
    assert!(driver.shows("Choose folder…"));
    assert!(!driver.shows("Choose script…"));
    driver.click("Set up");
    let settings = driver.saved();
    let added = settings.backends.last().unwrap();
    assert_eq!(added.kind, CodingBackend::Codex);
    assert_eq!(added.executable, "/opt/codex/bin/codex");
    assert_eq!(added.runtime_root, "/opt/codex");
    assert_eq!(added.adapter_script, None);
}

#[gpui_kit::test]
fn acp_agent_row_sign_in_button_drives_in_app_login_dialog(cx: &mut TestAppContext) {
    let antigravity = ACP_AGENT_PRESETS
        .iter()
        .find(|p| p.id == "antigravity")
        .unwrap();
    let session = a206_core::Id::new_v4();
    let login_url = "https://accounts.example.test/oauth?client=agy".to_owned();
    let mut sample = Sample::new();
    sample
        .snapshot
        .settings
        .backends
        .push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: "/opt/antigravity/bin/agy".to_owned(),
            runtime_root: "/opt/antigravity".to_owned(),
            adapter_script: None,
            program_directories: false,
            agent: Some(antigravity.agent()),
        });
    {
        let login_url = login_url.clone();
        answering(&mut sample, move |command| match command {
            Command::StartBackendLogin { agent } if agent == "antigravity" => {
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session,
                    agent: agent.clone(),
                    phase: a206_core::BackendLoginPhase::Running,
                    output: format!("Open {login_url} to continue.\nEnter code: "),
                    urls: vec![login_url.clone()],
                    exit_code: None,
                    error: None,
                    existing: false,
                }))
            }
            Command::BackendLoginStatus { session: id } if *id == session => {
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session,
                    agent: "antigravity".into(),
                    phase: a206_core::BackendLoginPhase::Running,
                    output: format!("Open {login_url} to continue.\nEnter code: "),
                    urls: vec![login_url.clone()],
                    exit_code: None,
                    error: None,
                    existing: false,
                }))
            }
            Command::SendBackendLoginInput { session: id, .. } if *id == session => {
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session,
                    agent: "antigravity".into(),
                    phase: a206_core::BackendLoginPhase::Succeeded,
                    output: "Signed in!".into(),
                    urls: vec![login_url.clone()],
                    exit_code: Some(0),
                    error: None,
                    existing: false,
                }))
            }
            Command::CancelBackendLogin { session: id } if *id == session => {
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session,
                    agent: "antigravity".into(),
                    phase: a206_core::BackendLoginPhase::Cancelled,
                    output: "Cancelled".into(),
                    urls: vec![login_url.clone()],
                    exit_code: None,
                    error: None,
                    existing: false,
                }))
            }
            _ => None,
        });
    }
    let mut driver = providers(sample, cx);
    assert!(driver.shows("sign-in:Antigravity"));
    driver.click("sign-in:Antigravity");
    driver.settle();

    assert!(driver.shows("Open in browser"));
    assert!(driver.shows("Copy link"));
    driver.click("Copy link");
    let copied = driver.cx.read_from_clipboard().unwrap().text().unwrap();
    assert_eq!(copied, login_url);

    // Send an interactive reply and verify the session transitions to Succeeded
    // with carriage return (\r) as Enter.
    driver.click("Sign-in reply");
    driver.paste("123456");
    driver.click("Send");
    driver.settle();
    assert!(
        driver.sent().iter().any(|cmd| matches!(
            cmd,
            Command::SendBackendLoginInput { session: id, input }
                if *id == session && input.as_str() == "123456\r"
        )),
        "expected SendBackendLoginInput with CR: {:?}",
        driver.sent()
    );
    assert!(driver.shows("Done"));
    driver.click("Done");
    driver.settle();

    // Open again and cancel while running.
    driver.click("sign-in:Antigravity");
    driver.settle();
    driver.click("Cancel");
    driver.settle();
    assert!(
        driver.sent().iter().any(|cmd| matches!(
            cmd,
            Command::CancelBackendLogin { session: id } if *id == session
        )),
        "expected CancelBackendLogin: {:?}",
        driver.sent()
    );
    assert!(driver.shows("Try again"));
}

#[gpui_kit::test]
fn sign_in_dialog_does_not_auto_open_untrusted_hosts_and_respects_existing_session_ownership(
    cx: &mut TestAppContext,
) {
    let antigravity = ACP_AGENT_PRESETS
        .iter()
        .find(|p| p.id == "antigravity")
        .unwrap();
    let session = a206_core::Id::new_v4();
    let untrusted_url = "https://untrusted.example.org/phish".to_owned();
    let mut sample = Sample::new();
    sample
        .snapshot
        .settings
        .backends
        .push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: "/opt/antigravity/bin/agy".to_owned(),
            runtime_root: "/opt/antigravity".to_owned(),
            adapter_script: None,
            program_directories: false,
            agent: Some(antigravity.agent()),
        });
    {
        let untrusted_url = untrusted_url.clone();
        answering(&mut sample, move |command| match command {
            Command::StartBackendLogin { agent } if agent == "antigravity" => {
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session,
                    agent: agent.clone(),
                    phase: a206_core::BackendLoginPhase::Running,
                    output: format!("Open {untrusted_url}"),
                    urls: vec![untrusted_url.clone()],
                    exit_code: None,
                    error: None,
                    // Pretend another window started this session.
                    existing: true,
                }))
            }
            Command::BackendLoginStatus { session: id } if *id == session => {
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session,
                    agent: "antigravity".into(),
                    phase: a206_core::BackendLoginPhase::Running,
                    output: format!("Open {untrusted_url}"),
                    urls: vec![untrusted_url.clone()],
                    exit_code: None,
                    error: None,
                    existing: true,
                }))
            }
            _ => None,
        });
    }
    let mut driver = providers(sample, cx);
    driver.gateway.update(driver.cx, |g, _| g.local = true);
    driver.click("sign-in:Antigravity");
    driver.settle();
    // An unlisted host is never auto-opened in the browser; the user must click manually.
    assert!(driver.shows("Open in browser"));
    assert!(driver.shows("Copy link"));
    // Closing via Escape must NOT cancel a session started by another window (existing == true).
    driver.press("escape");
    driver.settle();
    assert!(
        !driver
            .sent()
            .iter()
            .any(|cmd| matches!(cmd, Command::CancelBackendLogin { .. })),
        "closing a dialog attached to an existing session must not cancel it: {:?}",
        driver.sent()
    );
}

#[gpui_kit::test]
fn quitting_the_app_cancels_owned_sign_in_session(cx: &mut TestAppContext) {
    let antigravity = ACP_AGENT_PRESETS
        .iter()
        .find(|p| p.id == "antigravity")
        .unwrap();
    let session = a206_core::Id::new_v4();
    let cancelled = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut sample = Sample::new();
    sample
        .snapshot
        .settings
        .backends
        .push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: "/opt/antigravity/bin/agy".to_owned(),
            runtime_root: "/opt/antigravity".to_owned(),
            adapter_script: None,
            program_directories: false,
            agent: Some(antigravity.agent()),
        });
    {
        let cancelled = cancelled.clone();
        answering(&mut sample, move |command| match command {
            Command::StartBackendLogin { agent } if agent == "antigravity" => {
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session,
                    agent: agent.clone(),
                    phase: a206_core::BackendLoginPhase::Running,
                    output: "Waiting for sign-in...".into(),
                    urls: vec![],
                    exit_code: None,
                    error: None,
                    existing: false,
                }))
            }
            Command::BackendLoginStatus { session: id } if *id == session => {
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session,
                    agent: "antigravity".into(),
                    phase: a206_core::BackendLoginPhase::Running,
                    output: "Waiting for sign-in...".into(),
                    urls: vec![],
                    exit_code: None,
                    error: None,
                    existing: false,
                }))
            }
            Command::CancelBackendLogin { session: id } => {
                cancelled.lock().unwrap().push(*id);
                Some(Reply::BackendLogin(a206_core::BackendLoginState {
                    session: *id,
                    agent: "antigravity".into(),
                    phase: a206_core::BackendLoginPhase::Cancelled,
                    output: "Cancelled".into(),
                    urls: vec![],
                    exit_code: None,
                    error: None,
                    existing: false,
                }))
            }
            _ => None,
        });
    }
    {
        let mut driver = providers(sample, cx);
        driver.click("sign-in:Antigravity");
        driver.settle();
        // Close the actual window first so window-owned entities (including
        // Workspace and Gateway) drop before app shutdown runs, matching the
        // title-bar close button order in `launch`.
        driver.cx.update(|window, _| window.remove_window());
    }
    cx.run_until_parked();
    cx.update(|cx| cx.shutdown());
    assert_eq!(
        *cancelled.lock().unwrap(),
        vec![session],
        "closing the window and quitting the desktop must cancel owned sign-in sessions"
    );
}

#[gpui_kit::test]
fn editing_coding_agent_with_missing_local_path_auto_detects_installed_path(
    cx: &mut TestAppContext,
) {
    let antigravity = ACP_AGENT_PRESETS
        .iter()
        .find(|p| p.id == "antigravity")
        .unwrap();
    let dir = std::env::temp_dir().join(format!("a206-agy-repair-{}", words()));
    let local_bin = dir.join(".local/bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    let real_agy = local_bin.join("agy");
    std::fs::write(&real_agy, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&real_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let real_agy_str = real_agy.display().to_string();
    let local_bin_str = local_bin.display().to_string();
    let stale_root = dir.join(".gemini/antigravity");
    let stale_agy = stale_root.join("bin/agy");

    let mut sample = Sample::new();
    sample
        .snapshot
        .settings
        .backends
        .push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: stale_agy.display().to_string(),
            runtime_root: stale_root.display().to_string(),
            adapter_script: None,
            program_directories: false,
            agent: Some(antigravity.agent()),
        });
    {
        let (real_agy_str, local_bin_str) = (real_agy_str.clone(), local_bin_str.clone());
        answering(&mut sample, move |command| match command {
            Command::DetectCodingAgent {
                kind: CodingBackend::Acp,
                agent: Some(id),
            } if id == "antigravity" => {
                Some(Reply::DetectedCodingAgent(a206_core::DetectedCodingAgent {
                    executable: Some(real_agy_str.clone()),
                    runtime_root: Some(local_bin_str.clone()),
                    adapter_script: None,
                    note: None,
                }))
            }
            _ => None,
        });
    }
    let mut driver = providers(sample, cx);
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.local = true;
        cx.notify();
    });
    driver.draw();
    assert!(
        driver.shows("missing:Antigravity"),
        "row with stale ~/.gemini/antigravity/bin/agy path must show Path missing"
    );

    driver.click("agent:Antigravity");
    driver.settle();
    driver.click("Save");
    let settings = driver.saved();
    let repaired = settings
        .backends
        .iter()
        .find(|b| b.serves(CodingBackend::Acp, Some("antigravity")))
        .expect("repaired Antigravity entry");
    assert_eq!(repaired.executable, real_agy_str);
    assert_eq!(repaired.runtime_root, local_bin_str);

    // Editing a coding agent whose local paths already exist must NOT trigger
    // automatic detection or overwrite the user's chosen installation.
    let mut valid_sample = Sample::new();
    valid_sample
        .snapshot
        .settings
        .backends
        .push(a206_core::BackendConfig {
            kind: CodingBackend::Acp,
            executable: real_agy_str.clone(),
            runtime_root: local_bin_str.clone(),
            adapter_script: None,
            program_directories: false,
            agent: Some(antigravity.agent()),
        });
    let detected = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let detected = detected.clone();
        answering(&mut valid_sample, move |command| match command {
            Command::DetectCodingAgent { .. } => {
                detected.store(true, std::sync::atomic::Ordering::SeqCst);
                Some(Reply::DetectedCodingAgent(a206_core::DetectedCodingAgent {
                    executable: Some("/opt/other/bin/agy".to_owned()),
                    runtime_root: Some("/opt/other".to_owned()),
                    adapter_script: None,
                    note: None,
                }))
            }
            _ => None,
        });
    }
    let mut valid_driver = providers(valid_sample, cx);
    valid_driver.gateway.update(valid_driver.cx, |gw, cx| {
        gw.local = true;
        cx.notify();
    });
    valid_driver.draw();
    assert!(!valid_driver.shows("missing:Antigravity"));
    valid_driver.click("agent:Antigravity");
    valid_driver.settle();
    assert!(
        !detected.load(std::sync::atomic::Ordering::SeqCst),
        "valid local coding agent must not auto-detect on Edit"
    );
    std::fs::remove_dir_all(&dir).ok();
}
