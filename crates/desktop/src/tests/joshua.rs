//! Joshua: what is saved when an engine is added or changed, what is sent
//! after it, and getting models for one.
use super::{Driver, answering, open};
use crate::places::{Place, Section};
use crate::sample::Sample;
use a206_core::joshua::draft::next_free_port;
use a206_core::{
    Command, HubGgufFile, Id, JoshuaBackend, JoshuaHost, JoshuaInstanceConfig, JoshuaInstanceState,
    JoshuaRunState, JoshuaValueKind, Reply,
};
use gpui_kit::TestAppContext;

const JOSHUA: Place = Place::Settings(Section::Joshua);

/// The page on a gateway that takes what it is sent. It finds joshua
/// installed where it looks when `installed`.
fn joshua(mut sample: Sample, installed: bool, cx: &mut TestAppContext) -> Driver<'_> {
    let known = sample.snapshot.joshua_instances.clone();
    answering(&mut sample, move |command| match command {
        Command::SaveJoshuaInstance { config } => {
            let engine = JoshuaInstanceState::new(config.clone());
            Some(Reply::JoshuaInstance(Box::new(engine)))
        }
        Command::RefreshJoshuaInstance { .. } => {
            let mut engine = known[1].clone();
            if !installed {
                engine.installed_version = None;
            }
            Some(Reply::JoshuaInstance(Box::new(engine)))
        }
        Command::StartJoshuaInstance { .. }
        | Command::RestartJoshuaInstance { .. }
        | Command::InstallJoshua { .. }
        | Command::LoadJoshuaModel { .. }
        | Command::DeleteJoshuaModel { .. }
        | Command::DownloadHubModel { .. } => Some(Reply::Ok),
        _ => None,
    });
    open(sample, JOSHUA, cx)
}

/// A label made while the test runs.
fn label(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

fn is_saved(command: Command) -> JoshuaInstanceConfig {
    match command {
        Command::SaveJoshuaInstance { config } => config,
        other => panic!("{other:?}"),
    }
}

impl Driver<'_> {
    /// The engine that was saved, and what was sent after it.
    fn saved_engine(&mut self) -> (JoshuaInstanceConfig, Vec<Command>) {
        self.settle();
        let mut sent = self.sent();
        (is_saved(sent.remove(0)), sent)
    }

    /// Open the form of the first engine, which runs.
    fn edit_first(&mut self, name: &str) {
        self.click(label(format!("more:{name}")));
        self.click("menu:Edit…");
    }
}

#[gpui_kit::test]
fn an_engine_inside_the_gateway_starts_once_it_is_added(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let port = next_free_port(&sample.snapshot.joshua_instances);
    let mut driver = joshua(sample, false, cx);
    driver.click("Add an engine…");
    driver.click("Add");
    let (engine, then) = driver.saved_engine();
    assert!(engine.embedded);
    assert_eq!(engine.local_port, port, "one no other engine uses");
    assert_eq!(then, [Command::StartJoshuaInstance { id: engine.id }]);
    driver.click("Add an engine…");
    driver.click("Start it now");
    driver.click("Add");
    assert_eq!(driver.saved_engine().1, [], "only added");
}

#[gpui_kit::test]
fn an_engine_elsewhere_starts_only_where_joshua_is_installed(cx: &mut TestAppContext) {
    for installed in [true, false] {
        let mut driver = joshua(Sample::new(), installed, cx);
        driver.click("Add an engine…");
        driver.click("Runs");
        driver.click("menu:On another computer, over SSH");
        driver.click("Add");
        assert_eq!(driver.sent(), [], "it needs an address");
        driver.click("SSH address");
        driver.paste("ssh://me@workshop");
        driver.click("Add");
        let (engine, then) = driver.saved_engine();
        assert_eq!(engine.name, "Remote Joshua", "named for what runs it");
        let endpoint = "ssh://me@workshop".to_owned();
        assert!(matches!(engine.host, JoshuaHost::Ssh { endpoint: to, .. } if to == endpoint));
        let id = engine.id;
        let mut expected = vec![Command::RefreshJoshuaInstance { id }];
        if installed {
            expected.push(Command::StartJoshuaInstance { id });
        }
        assert_eq!(then, expected);
    }
}

#[gpui_kit::test]
fn a_running_engine_restarts_with_changes_but_stays_where_it_is(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let was = sample.snapshot.joshua_instances[0].config.clone();
    let mut driver = joshua(sample, true, cx);
    driver.edit_first(&was.name);
    driver.click("Speed & memory");
    driver.click("Context window");
    driver.paste("65536");
    driver.click("Save");
    let (engine, then) = driver.saved_engine();
    let mut expected = was.clone();
    expected.options.n_ctx = Some(65_536);
    expected.options.expert_placement = Some("host".to_owned());
    expected.options.flags = Some(Vec::new());
    assert_eq!(engine, expected, "nothing else changed");
    assert_eq!(then, [Command::RestartJoshuaInstance { id: was.id }]);
    driver.edit_first(&was.name);
    driver.click("Port on the gateway’s computer");
    driver.press("secondary-a");
    driver.paste("9000");
    driver.click("Save");
    assert_eq!(driver.sent(), [], "it must be stopped first");
    driver.snapshot(|snapshot| {
        snapshot.joshua_instances[0].run_state = JoshuaRunState::Stopped;
    });
    driver.click("Save");
    let (engine, then) = driver.saved_engine();
    assert_eq!(engine.local_port, 9000);
    assert_eq!(then, [], "it was not running");
}

#[gpui_kit::test]
fn any_option_of_the_engine_can_be_set(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let Some(Reply::JoshuaOptions(catalog)) = (sample.answers)(&Command::JoshuaOptions) else {
        panic!("no options");
    };
    let groups = catalog.groups();
    let options = groups.iter().flat_map(|(_, options)| options);
    let mut switches = options.filter(|spec| {
        spec.kind == JoshuaValueKind::Switch && catalog.has(spec.feature.as_deref())
    });
    let switch = switches
        .next()
        .expect("an engine with a switch")
        .name
        .clone();
    let mut driver = joshua(sample, true, cx);
    driver.click("Add an engine…");
    driver.click("All options");
    driver.click("Find an option");
    driver.paste(&switch);
    driver.click(label(format!("--{switch}")));
    driver.click("Add");
    let (engine, _) = driver.saved_engine();
    let flags = engine.options.flags.unwrap();
    assert_eq!(flags.len(), 1);
    assert_eq!((&flags[0].name, flags[0].values.len()), (&switch, 0));
}

#[gpui_kit::test]
fn other_programs_need_an_address_and_a_key(cx: &mut TestAppContext) {
    let mut driver = joshua(Sample::new(), true, cx);
    driver.click("Add an engine…");
    driver.click("Other programs");
    driver.click("Let other programs use this engine");
    driver.click("Add");
    assert_eq!(driver.sent(), []);
    driver.click("Names they use");
    driver.paste("workstation.local");
    driver.click("Key they send");
    driver.click("menu:Other programs");
    driver.click("API: Model management");
    driver.click("Add");
    let (engine, _) = driver.saved_engine();
    let expose = engine.expose.unwrap();
    assert_eq!(expose.credential, "outside-tools");
    assert_eq!(expose.origin().unwrap(), "https://workstation.local:11500");
    assert!(expose.apis.iter().any(|api| api.changes_server()));
    driver.click("Add an engine…");
    driver.click("Other programs");
    driver.click("Let other programs use this engine");
    driver.click("Engine");
    driver.click("Runs");
    driver.click("menu:As its own program");
    assert!(!driver.shows("Other programs"));
    driver.click("Add");
    assert_eq!(driver.saved_engine().0.expose, None, "it serves its own");
}

#[gpui_kit::test]
fn a_model_is_found_and_downloaded_once(cx: &mut TestAppContext) {
    let sample = Sample::new();
    // The last on the page, whose button the driver finds.
    let engine = sample.snapshot.joshua_instances.last().unwrap();
    let engine = engine.config.id;
    let search = Command::SearchModelHub {
        query: String::new(),
        limit: 1,
    };
    let Some(Reply::HubModels(found)) = (sample.answers)(&search) else {
        panic!("nothing found");
    };
    let repo_id = found[1].repo_id.clone();
    let list = Command::ListHubModelFiles {
        repo_id: repo_id.clone(),
    };
    let Some(Reply::HubFiles(files)) = (sample.answers)(&list) else {
        panic!("no files");
    };
    let unchecked = files.iter().filter(|file| file.sha256.is_none()).count();
    assert_eq!(unchecked, 1);
    let file: HubGgufFile = files[1].clone();
    let mut driver = joshua(sample, true, cx);
    driver.click("Get a model…");
    driver.click("Search Hugging Face");
    driver.paste("anything");
    driver.press("enter");
    driver.click(label(format!("repo:{repo_id}")));
    // The last of two that have a checksum.
    driver.click("Download");
    let command = Command::DownloadHubModel {
        instance_id: engine,
        repo_id: repo_id.clone(),
        file_path: file.path.clone(),
    };
    assert_eq!(driver.sent_once(), command);
    let name = file.path.clone();
    let folder = a206_runtime::joshua::hub_model_folder(&repo_id, &file.path).unwrap();
    let basename = file.path.rsplit('/').next().unwrap();
    let rel_path = format!("{folder}/{basename}");
    driver.snapshot(|snapshot| {
        let mut coming = snapshot.downloads.pop().unwrap();
        (coming.id, coming.sha256) = (Id::new_v4(), file.sha256);
        (coming.name, coming.joshua_instance) = (name, Some(engine));
        coming.state = a206_core::DownloadState::Complete;
        snapshot.downloads.push(coming);
        let inst = snapshot
            .joshua_instances
            .iter_mut()
            .find(|i| i.config.id == engine)
            .unwrap();
        inst.models.push(a206_core::JoshuaModelInfo {
            id: rel_path.clone(),
            path: Some(rel_path),
            size_bytes: Some(file.size_bytes),
            quantization: file.quantization.clone(),
            loaded: false,
            n_ctx: None,
            max_context_length: None,
            backend: None,
            in_flight: None,
            max_concurrency: None,
        });
    });
    driver.click("Download");
    let Command::DownloadHubModel { file_path, .. } = driver.sent_once() else {
        panic!("another file");
    };
    assert_eq!(file_path, files[0].path, "the other is in the folder");
    // Once deleted from the engine's model inventory, it can be downloaded
    // again even though the completed download remains in history.
    driver.snapshot(|snapshot| {
        let inst = snapshot
            .joshua_instances
            .iter_mut()
            .find(|i| i.config.id == engine)
            .unwrap();
        inst.models.pop();
    });
    driver.click("Download");
    let Command::DownloadHubModel { file_path, .. } = driver.sent_once() else {
        panic!("re-download deleted file");
    };
    assert_eq!(file_path, file.path);
}

#[gpui_kit::test]
fn an_install_builds_what_was_chosen(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let id = sample.snapshot.joshua_instances[1].config.id;
    let mut driver = joshua(sample, true, cx);
    driver.click("Reinstall…");
    driver.click("Reinstall");
    let install = Command::InstallJoshua { id, update: true };
    assert_eq!(driver.sent(), std::slice::from_ref(&install));
    driver.click("GPU support");
    driver.click("menu:Let me choose");
    driver.click(label(format!(
        "Backend: {} (experimental)",
        JoshuaBackend::Vulkan.label()
    )));
    driver.click("Reinstall");
    let (engine, then) = driver.saved_engine();
    let chosen = [JoshuaBackend::Cuda, JoshuaBackend::Vulkan];
    assert_eq!(engine.build_backends.as_deref(), Some(&chosen[..]));
    assert_eq!(then, [install]);
}

#[gpui_kit::test]
fn a_model_is_loaded_with_a_context_window_of_its_own(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let engine = sample.snapshot.joshua_instances[0].clone();
    let model = engine.models.iter().find(|model| !model.loaded).unwrap();
    let mut driver = joshua(sample, true, cx);
    driver.click("Load…");
    driver.click("Context window");
    driver.paste("0");
    driver.click("Load");
    assert_eq!(driver.sent(), [], "not a window");
    driver.press("backspace");
    driver.paste("32768");
    driver.click("Load");
    let load = Command::LoadJoshuaModel {
        instance_id: engine.config.id,
        model: model.id.clone(),
        n_ctx: Some(32_768),
    };
    assert_eq!(driver.sent_once(), load);
    driver.settle();
    driver.click(label(format!("more:{}", model.id)));
    driver.click("menu:Delete the file…");
    driver.confirm();
    let delete = Command::DeleteJoshuaModel {
        instance_id: engine.config.id,
        path: model.path.clone().unwrap(),
    };
    assert_eq!(driver.sent_once(), delete);
}

#[gpui_kit::test]
fn model_browser_switches_to_openface_and_downloads_split_gguf_as_one_group(
    cx: &mut TestAppContext,
) {
    let mut sample = Sample::new();
    let engine_id = sample.snapshot.joshua_instances[0].config.id;
    let stem = Id::new_v4().simple().to_string();
    let repo_id = format!("org/{stem}");
    let shard1 = format!("Q4_K_M/{stem}-Q4_K_M-00001-of-00002.gguf");
    let shard2 = format!("Q4_K_M/{stem}-Q4_K_M-00002-of-00002.gguf");
    let sha1 = format!("{0}{0}", Id::new_v4().simple());
    let sha2 = format!("{0}{0}", Id::new_v4().simple());

    let repo_for_search = repo_id.clone();
    let shard1_ret = shard1.clone();
    let shard2_ret = shard2.clone();
    let seen_reads = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen_reads_cb = seen_reads.clone();
    answering(&mut sample, move |command| match command {
        Command::ListOpenFaceMirrors => {
            seen_reads_cb.borrow_mut().push(command.clone());
            Some(Reply::OpenFaceMirrors(vec![a206_core::OpenFaceMirror {
                id: "us-chi".into(),
                name: "OpenFace Mirror (US Chicago)".into(),
                region: "US".into(),
                url: "https://us.mirror.openface.co".into(),
                primary: true,
            }]))
        }
        Command::SearchModelSource {
            source: a206_core::ModelSource::OpenFace,
            ..
        } => {
            seen_reads_cb.borrow_mut().push(command.clone());
            Some(Reply::HubModels(vec![a206_core::HubModelSummary {
                repo_id: repo_for_search.clone(),
                downloads: 0,
                likes: 0,
                tags: vec!["gguf".into()],
                source: a206_core::ModelSource::OpenFace,
                seeders: Some(12),
                total_size_bytes: Some(8 << 30),
            }]))
        }
        Command::ListModelSourceFiles {
            source: a206_core::ModelSource::OpenFace,
            ..
        } => {
            seen_reads_cb.borrow_mut().push(command.clone());
            Some(Reply::HubFiles(vec![
                HubGgufFile {
                    path: shard1_ret.clone(),
                    size_bytes: 4 << 30,
                    quantization: Some("Q4_K_M".into()),
                    download_url: String::new(),
                    sha256: Some(sha1.clone()),
                    source: a206_core::ModelSource::OpenFace,
                    split: a206_core::parse_gguf_split(&shard1_ret),
                },
                HubGgufFile {
                    path: shard2_ret.clone(),
                    size_bytes: 4 << 30,
                    quantization: Some("Q4_K_M".into()),
                    download_url: String::new(),
                    sha256: Some(sha2.clone()),
                    source: a206_core::ModelSource::OpenFace,
                    split: a206_core::parse_gguf_split(&shard2_ret),
                },
            ]))
        }
        Command::DownloadModelFiles { .. } => Some(Reply::Ok),
        _ => None,
    });

    let mut driver = open(sample, Place::Models(None), cx);
    driver.click("model-source:openface");
    driver.click("Search OpenFace");
    driver.paste(&stem);
    driver.press("enter");
    driver.click(label(format!("repo:{repo_id}")));

    assert_eq!(
        *seen_reads.borrow(),
        vec![
            Command::ListOpenFaceMirrors,
            Command::SearchModelSource {
                source: a206_core::ModelSource::OpenFace,
                query: stem.clone(),
                limit: 30,
                mirror: Some("https://us.mirror.openface.co".into()),
            },
            Command::ListModelSourceFiles {
                source: a206_core::ModelSource::OpenFace,
                repo_id: repo_id.clone(),
                mirror: Some("https://us.mirror.openface.co".into()),
            },
        ]
    );

    // Split shards collapse into one row with a single "Download 2 parts" action.
    driver.click("Download 2 parts");
    assert_eq!(
        driver.sent_once(),
        Command::DownloadModelFiles {
            source: a206_core::ModelSource::OpenFace,
            instance_id: engine_id,
            repo_id,
            file_paths: vec![shard1, shard2],
            group_label: Some(format!("{stem}-Q4_K_M.gguf")),
            mirror: Some("https://us.mirror.openface.co".into()),
        }
    );
}

#[gpui_kit::test]
fn model_browser_keeps_hugging_face_working_and_guides_restart_for_openface_on_outdated_gateway(
    cx: &mut TestAppContext,
) {
    let mut sample = Sample::new();
    let engine_id = sample.snapshot.joshua_instances[0].config.id;
    let stem = format!("compat-{}", Id::new_v4().simple());
    let repo_id = format!("org/{stem}-GGUF");
    let gguf_path = format!("{stem}-Q4_K_M.gguf");
    let sha = format!("{0}{0}", Id::new_v4().simple());

    let seen_reads = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen_cb = seen_reads.clone();
    let repo_ret = repo_id.clone();
    let path_ret = gguf_path.clone();
    answering(&mut sample, move |command| match command {
        Command::SearchModelHub { .. } => {
            seen_cb.borrow_mut().push(command.clone());
            Some(Reply::HubModels(vec![a206_core::HubModelSummary {
                repo_id: repo_ret.clone(),
                downloads: 120,
                likes: 4,
                tags: vec!["gguf".into()],
                source: a206_core::ModelSource::HuggingFace,
                seeders: None,
                total_size_bytes: None,
            }]))
        }
        Command::ListHubModelFiles { .. } => {
            seen_cb.borrow_mut().push(command.clone());
            Some(Reply::HubFiles(vec![HubGgufFile {
                path: path_ret.clone(),
                size_bytes: 2 << 30,
                quantization: Some("Q4_K_M".into()),
                download_url: String::new(),
                sha256: Some(sha.clone()),
                source: a206_core::ModelSource::HuggingFace,
                split: None,
            }]))
        }
        Command::DownloadHubModel { .. } => Some(Reply::Ok),
        Command::ListOpenFaceMirrors
        | Command::SearchModelSource { .. }
        | Command::ListModelSourceFiles { .. }
        | Command::DownloadModelFiles { .. } => {
            panic!("outdated gateway must not receive unsupported command: {command:?}");
        }
        _ => None,
    });

    let mut driver = open(sample, Place::Models(None), cx);
    let outdated_info = serde_json::json!({
        "version": "0.1.0",
        "protocol": 1,
        "build": format!("0.1.0+older-{}", Id::new_v4().simple()),
        "pid": 202,
        "uptime_seconds": 10,
        "data_dir": "/tmp",
        "active_runs": 0,
        "active_downloads": 0,
    });
    let report = a206_core::GatewayReport::new(
        "Local".to_owned(),
        a206_core::GatewayPhase::Running,
        Some(serde_json::from_value(outdated_info).unwrap()),
        None,
    );
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report);
        cx.notify();
    });
    driver.draw();

    // Hugging Face search, file listing, and single-file download use the
    // established Hub commands that older gateways understand.
    driver.click("Search Hugging Face");
    driver.paste(&stem);
    driver.press("enter");
    driver.click(label(format!("repo:{repo_id}")));
    assert_eq!(
        *seen_reads.borrow(),
        vec![
            Command::SearchModelHub {
                query: stem.clone(),
                limit: 30,
            },
            Command::ListHubModelFiles {
                repo_id: repo_id.clone(),
            },
        ]
    );
    driver.click("Download");
    assert_eq!(
        driver.sent_once(),
        Command::DownloadHubModel {
            instance_id: engine_id,
            repo_id,
            file_path: gguf_path,
        }
    );

    // Switching to OpenFace on an outdated gateway must not fire unsupported
    // commands; it shows restart guidance instead.
    driver.click("model-source:openface");
    assert!(driver.shows("model-search-failed"));
}

#[gpui_kit::test]
fn pause_and_resume_downloads_guide_restart_on_outdated_gateway(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let active_id = Id::new_v4();
    let paused_id = Id::new_v4();
    sample.snapshot.downloads = vec![
        a206_core::Download {
            id: active_id,
            name: "running.gguf".into(),
            source: "https://huggingface.co/org/repo/resolve/main/running.gguf".into(),
            received: 1024,
            total: Some(4096),
            state: a206_core::DownloadState::Running,
            error: None,
            failure: None,
            joshua_instance: None,
            sha256: None,
            group: None,
            transport: a206_core::DownloadTransport::Http,
            peers: None,
            resumable: true,
        },
        a206_core::Download {
            id: paused_id,
            name: "paused.gguf".into(),
            source: "https://huggingface.co/org/repo/resolve/main/paused.gguf".into(),
            received: 2048,
            total: Some(4096),
            state: a206_core::DownloadState::Paused,
            error: None,
            failure: None,
            joshua_instance: None,
            sha256: None,
            group: None,
            transport: a206_core::DownloadTransport::Http,
            peers: None,
            resumable: true,
        },
    ];
    let mut driver = open(sample, Place::Downloads, cx);
    let outdated_info = serde_json::json!({
        "version": "0.1.0",
        "protocol": 1,
        "build": format!("0.1.0+older-{}", Id::new_v4().simple()),
        "pid": 404,
        "uptime_seconds": 15,
        "data_dir": "/tmp",
        "active_runs": 0,
        "active_downloads": 1,
    });
    let report = a206_core::GatewayReport::new(
        "Local".to_owned(),
        a206_core::GatewayPhase::Running,
        Some(serde_json::from_value(outdated_info).unwrap()),
        None,
    );
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(report);
        cx.notify();
    });
    driver.draw();

    // Pause and Resume must not send unsupported commands to an outdated gateway;
    // they surface restart guidance in the gateway failure banner instead.
    driver.click("Pause");
    assert!(driver.sent().is_empty());
    let failure = driver
        .gateway
        .read_with(driver.cx, |gw, _| gw.failure.clone())
        .expect("outdated Pause must report restart guidance");
    assert_eq!(failure.report.kind, a206_core::ErrorKind::Protocol);
    assert!(failure.report.message.contains("Restart the gateway"));

    driver.click("Resume");
    assert!(driver.sent().is_empty());

    // Cancel uses the established CancelDownload command and still works.
    driver.click("Cancel");
    assert!(matches!(
        driver.sent_once(),
        Command::CancelDownload { id } if id == active_id || id == paused_id
    ));
}

#[gpui_kit::test]
fn joshua_hub_modal_guards_split_gguf_download_and_preserves_error_cause_on_outdated_gateway(
    cx: &mut TestAppContext,
) {
    let mut sample = Sample::new();
    let stem = format!("modal-split-{}", Id::new_v4().simple());
    let repo_id = format!("org/{stem}-GGUF");
    let shard1 = format!("{stem}-Q4_K_M-00001-of-00002.gguf");
    let shard2 = format!("{stem}-Q4_K_M-00002-of-00002.gguf");
    let sha1 = format!("{0}{0}", Id::new_v4().simple());
    let sha2 = format!("{0}{0}", Id::new_v4().simple());
    let repo_ret = repo_id.clone();
    let s1 = shard1.clone();
    let s2 = shard2.clone();
    answering(&mut sample, move |command| match command {
        Command::SearchModelHub { .. } => {
            Some(Reply::HubModels(vec![a206_core::HubModelSummary {
                repo_id: repo_ret.clone(),
                downloads: 50,
                likes: 2,
                tags: vec!["gguf".into()],
                source: a206_core::ModelSource::HuggingFace,
                seeders: None,
                total_size_bytes: None,
            }]))
        }
        Command::ListHubModelFiles { .. } => Some(Reply::HubFiles(vec![
            HubGgufFile {
                path: s1.clone(),
                size_bytes: 2 << 30,
                quantization: Some("Q4_K_M".into()),
                download_url: String::new(),
                sha256: Some(sha1.clone()),
                source: a206_core::ModelSource::HuggingFace,
                split: a206_core::parse_gguf_split(&s1),
            },
            HubGgufFile {
                path: s2.clone(),
                size_bytes: 2 << 30,
                quantization: Some("Q4_K_M".into()),
                download_url: String::new(),
                sha256: Some(sha2.clone()),
                source: a206_core::ModelSource::HuggingFace,
                split: a206_core::parse_gguf_split(&s2),
            },
        ])),
        Command::DownloadModelFiles { .. } => {
            panic!("outdated gateway must not receive DownloadModelFiles from Joshua Hub modal");
        }
        _ => None,
    });

    let mut driver = open(sample, Place::Settings(Section::Joshua), cx);
    let outdated_info = serde_json::json!({
        "version": "0.1.0",
        "protocol": 1,
        "build": format!("0.1.0+older-{}", Id::new_v4().simple()),
        "pid": 505,
        "uptime_seconds": 9,
        "data_dir": "/tmp",
        "active_runs": 0,
        "active_downloads": 0,
    });
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(a206_core::GatewayReport::new(
            "Local".to_owned(),
            a206_core::GatewayPhase::Running,
            Some(serde_json::from_value(outdated_info).unwrap()),
            None,
        ));
        cx.notify();
    });
    driver.draw();

    driver.click("Get a model…");
    driver.paste(&stem);
    driver.press("enter");
    driver.click(label(format!("repo:{repo_id}")));
    driver.click("Download 2 parts");
    assert!(driver.sent().is_empty());

    // Cause chaining preserves correlation ID and original cause chain.
    let corr = Id::new_v4();
    let cause = a206_core::ErrorReport::new(
        a206_core::ErrorKind::Unavailable,
        "gateway connection was lost",
    )
    .with_correlation(corr);
    let wrapped = crate::pages::models::outdated_gateway_error_with_cause("test", cause.clone());
    assert_eq!(wrapped.kind, a206_core::ErrorKind::Protocol);
    assert_eq!(wrapped.correlation, Some(corr));
    assert_eq!(wrapped.source.as_deref(), Some(&cause));
}

#[gpui_kit::test]
fn different_build_with_model_sources_capability_keeps_openface_and_pause_working(
    cx: &mut TestAppContext,
) {
    let mut sample = Sample::new();
    let engine_id = sample.snapshot.joshua_instances[0].config.id;
    let active_id = Id::new_v4();
    sample.snapshot.downloads = vec![a206_core::Download {
        id: active_id,
        name: "running.gguf".into(),
        source: "https://huggingface.co/org/repo/resolve/main/running.gguf".into(),
        received: 1024,
        total: Some(4096),
        state: a206_core::DownloadState::Running,
        error: None,
        failure: None,
        joshua_instance: Some(engine_id),
        sha256: None,
        group: None,
        transport: a206_core::DownloadTransport::Http,
        peers: None,
        resumable: true,
    }];
    let stem = format!("compat-cap-{}", Id::new_v4().simple());
    let repo_id = format!("org/{stem}-GGUF");
    let repo_ret = repo_id.clone();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen_cb = seen.clone();
    answering(&mut sample, move |command| match command {
        Command::ListOpenFaceMirrors => {
            seen_cb.borrow_mut().push(command.clone());
            Some(Reply::OpenFaceMirrors(vec![]))
        }
        Command::SearchModelSource {
            source: a206_core::ModelSource::OpenFace,
            ..
        } => {
            seen_cb.borrow_mut().push(command.clone());
            Some(Reply::HubModels(vec![a206_core::HubModelSummary {
                repo_id: repo_ret.clone(),
                downloads: 0,
                likes: 0,
                tags: vec!["gguf".into()],
                source: a206_core::ModelSource::OpenFace,
                seeders: Some(8),
                total_size_bytes: Some(4 << 30),
            }]))
        }
        Command::PauseDownload { .. } => Some(Reply::Ok),
        _ => None,
    });

    let mut driver = open(sample, Place::Models(None), cx);
    // Different build ID, but gateway advertises `model_sources: true`.
    let compat_info = serde_json::json!({
        "version": "0.1.0",
        "protocol": 1,
        "build": format!("0.1.0+other-{}", Id::new_v4().simple()),
        "pid": 707,
        "uptime_seconds": 15,
        "data_dir": "/tmp",
        "active_runs": 0,
        "active_downloads": 1,
        "model_sources": true,
    });
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(a206_core::GatewayReport::new(
            "Local".to_owned(),
            a206_core::GatewayPhase::Running,
            Some(serde_json::from_value(compat_info).unwrap()),
            None,
        ));
        cx.notify();
    });
    driver.draw();

    // Outdated banner shows for the build mismatch, while OpenFace search works.
    assert!(driver.shows("Restart when idle"));
    driver.click("model-source:openface");
    driver.click("Search OpenFace");
    driver.paste(&stem);
    driver.press("enter");
    assert!(driver.shows(label(format!("repo:{repo_id}"))));
    assert_eq!(seen.borrow().len(), 2);

    // PauseDownload also works on the compatible different-build gateway.
    driver.go(Place::Downloads);
    driver.click("Pause");
    assert_eq!(driver.sent_once(), Command::PauseDownload { id: active_id });
}

#[gpui_kit::test]
fn try_again_on_cancelled_split_group_shows_refusal_on_incompatible_gateway(
    cx: &mut TestAppContext,
) {
    let mut sample = Sample::new();
    let engine_id = sample.snapshot.joshua_instances[0].config.id;
    let stem = format!("retry-split-{}", Id::new_v4().simple());
    let repo_id = format!("org/{stem}-GGUF");
    let shard1 = format!("{stem}-Q4_K_M-00001-of-00002.gguf");
    let shard2 = format!("{stem}-Q4_K_M-00002-of-00002.gguf");
    let sha1 = format!("{0}{0}", Id::new_v4().simple());
    let sha2 = format!("{0}{0}", Id::new_v4().simple());
    let group_id = Id::new_v4();
    let label_name = format!("{stem}-Q4_K_M.gguf");
    sample.snapshot.downloads = vec![
        a206_core::Download {
            id: Id::new_v4(),
            name: shard1.clone(),
            source: format!("https://huggingface.co/{repo_id}/resolve/main/{shard1}"),
            received: 0,
            total: Some(2 << 30),
            state: a206_core::DownloadState::Cancelled,
            error: None,
            failure: None,
            joshua_instance: Some(engine_id),
            sha256: Some(sha1.clone()),
            group: Some(Box::new(a206_core::DownloadGroup {
                id: group_id,
                label: label_name.clone(),
                part_index: 1,
                part_total: 2,
            })),
            transport: a206_core::DownloadTransport::Http,
            peers: None,
            resumable: true,
        },
        a206_core::Download {
            id: Id::new_v4(),
            name: shard2.clone(),
            source: format!("https://huggingface.co/{repo_id}/resolve/main/{shard2}"),
            received: 0,
            total: Some(2 << 30),
            state: a206_core::DownloadState::Cancelled,
            error: None,
            failure: None,
            joshua_instance: Some(engine_id),
            sha256: Some(sha2.clone()),
            group: Some(Box::new(a206_core::DownloadGroup {
                id: group_id,
                label: label_name,
                part_index: 2,
                part_total: 2,
            })),
            transport: a206_core::DownloadTransport::Http,
            peers: None,
            resumable: true,
        },
    ];
    let repo_ret = repo_id.clone();
    let s1 = shard1.clone();
    let s2 = shard2.clone();
    answering(&mut sample, move |command| match command {
        Command::SearchModelHub { .. } => {
            Some(Reply::HubModels(vec![a206_core::HubModelSummary {
                repo_id: repo_ret.clone(),
                downloads: 40,
                likes: 1,
                tags: vec!["gguf".into()],
                source: a206_core::ModelSource::HuggingFace,
                seeders: None,
                total_size_bytes: None,
            }]))
        }
        Command::ListHubModelFiles { .. } => Some(Reply::HubFiles(vec![
            HubGgufFile {
                path: s1.clone(),
                size_bytes: 2 << 30,
                quantization: Some("Q4_K_M".into()),
                download_url: String::new(),
                sha256: Some(sha1.clone()),
                source: a206_core::ModelSource::HuggingFace,
                split: a206_core::parse_gguf_split(&s1),
            },
            HubGgufFile {
                path: s2.clone(),
                size_bytes: 2 << 30,
                quantization: Some("Q4_K_M".into()),
                download_url: String::new(),
                sha256: Some(sha2.clone()),
                source: a206_core::ModelSource::HuggingFace,
                split: a206_core::parse_gguf_split(&s2),
            },
        ])),
        Command::DownloadModelFiles { .. } => {
            panic!("legacy gateway without model_sources must not receive DownloadModelFiles");
        }
        _ => None,
    });

    let mut driver = open(sample, Place::Models(None), cx);
    let legacy_info = serde_json::json!({
        "version": "0.1.0",
        "protocol": 1,
        "build": format!("0.1.0+legacy-{}", Id::new_v4().simple()),
        "pid": 808,
        "uptime_seconds": 15,
        "data_dir": "/tmp",
        "active_runs": 0,
        "active_downloads": 0,
    });
    driver.gateway.update(driver.cx, |gw, cx| {
        gw.take_report(a206_core::GatewayReport::new(
            "Local".to_owned(),
            a206_core::GatewayPhase::Running,
            Some(serde_json::from_value(legacy_info).unwrap()),
            None,
        ));
        cx.notify();
    });
    driver.draw();

    driver.click("Search Hugging Face");
    driver.paste(&stem);
    driver.press("enter");
    driver.click(label(format!("repo:{repo_id}")));
    assert!(!driver.shows("model-download-refused"));
    driver.click("Try again");
    assert!(driver.shows("model-download-refused"));
    assert!(driver.sent().is_empty());
}
