//! The Library's Extensions page, with its skills and MCP servers, and
//! Downloads.
use super::{Driver, answering, open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::extension::UiEvent;
use a206_core::{
    Capability, Command, McpServerConfig, PluginSummary, Reply, SkillText, ToolPolicy,
};
use gpui_kit::TestAppContext;
use std::collections::BTreeSet;

/// The sample's extension called `name`.
fn plugin(sample: &Sample, name: &str) -> PluginSummary {
    let mut plugins = sample.snapshot.plugins.iter();
    plugins.find(|plugin| plugin.name == name).unwrap().clone()
}

impl Driver<'_> {
    /// The MCP servers of the settings saved since the last call.
    fn saved_servers(&mut self) -> Vec<McpServerConfig> {
        match self.sent_once() {
            Command::SaveSettings(settings) => settings.mcp_servers,
            other => panic!("{other:?}"),
        }
    }
}

#[gpui_kit::test]
fn an_extension_is_turned_on_from_its_row(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let extension = plugin(&sample, "House style").id;
    let mut driver = open(sample, Place::Extensions, cx);
    driver.click("Enable House style");
    let enabled = true;
    assert_eq!(
        driver.sent_once(),
        Command::EnableExtension { extension, enabled }
    );
    assert!(!driver.shows("Uninstall…"), "the row did not open");
}

/// Each change of a permission sends all that are left, and shows at once.
#[gpui_kit::test]
fn permissions_are_given_one_by_one(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let style = plugin(&sample, "House style");
    assert!(style.granted.is_empty());
    answering(&mut sample, |command| {
        matches!(command, Command::GrantExtension { .. }).then_some(Reply::Ok)
    });
    let mut driver = open(sample, Place::Extensions, cx);
    // Nothing in it is what Enter does.
    driver.click("extension:House style");
    driver.press("enter");
    let grant = |capabilities: &[Capability]| Command::GrantExtension {
        extension: style.id.clone(),
        capabilities: capabilities.iter().copied().collect(),
    };
    let (network, read) = (Capability::Network, Capability::ReadWorkspace);
    assert_eq!(style.capabilities, BTreeSet::from([network, read]));
    let sets = [
        (network, vec![network]),
        (read, vec![network, read]),
        (network, vec![read]),
    ];
    for (pressed, set) in sets {
        driver.click(pressed.label());
        assert_eq!(driver.sent_once(), grant(&set));
        // The gateway tells of it.
        driver.snapshot(|snapshot| {
            let mut plugins = snapshot.plugins.iter_mut();
            let style = plugins.find(|plugin| plugin.id == style.id).unwrap();
            style.granted = set.into_iter().collect();
        });
    }
}

#[gpui_kit::test]
fn an_extension_is_uninstalled_only_once_the_user_agrees(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let extension = plugin(&sample, "House style").id;
    let mut driver = open(sample, Place::Extensions, cx);
    driver.click("extension:Workspace files");
    assert!(!driver.shows("Uninstall…"), "it comes with the app");
    driver.press("escape");
    driver.settle();
    driver.click("extension:House style");
    driver.click("Uninstall…");
    assert_eq!(driver.sent(), [], "it asks first");
    driver.confirm();
    assert_eq!(
        driver.sent_once(),
        Command::UninstallExtension { extension }
    );
}

/// What an agent prepared is installed by the digest reviewed, and its
/// permissions come up next.
#[gpui_kit::test]
fn a_package_is_read_and_sent_or_says_why_not(cx: &mut TestAppContext) {
    let folder = std::env::temp_dir().join(words());
    std::fs::create_dir(&folder).unwrap();
    let (manifest, module) = (folder.join("plugin.toml"), folder.join("a.wasm"));
    let (text, code) = (words(), words().into_bytes());
    std::fs::write(&manifest, &text).unwrap();
    let mut driver = open(Sample::new(), Place::Extensions, cx);
    driver.click("Install an extension");
    driver.paste(manifest.to_str().unwrap());
    driver.click("Module (.wasm)");
    driver.paste(module.to_str().unwrap());
    driver.click("Install");
    driver.settle();
    assert_eq!(driver.sent(), [], "there is no module yet");
    std::fs::write(&module, &code).unwrap();
    driver.click("Install");
    driver.settle();
    std::fs::remove_dir_all(&folder).unwrap();
    let package = Command::InstallExtension {
        manifest: text,
        module: code,
    };
    assert_eq!(driver.sent_once(), package);
}

#[gpui_kit::test]
fn a_prepared_extension_is_installed_or_dismissed(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let proposal = sample.snapshot.extension_proposals[0].clone();
    let named: &'static str = format!("proposal:{}", proposal.summary.name).leak();
    let (digest, installed) = (proposal.digest, proposal.summary);
    let asks = *installed.capabilities.iter().next().unwrap();
    answering(&mut sample, move |command| match command {
        Command::InstallProposal { .. } => Some(Reply::Extension(Box::new(installed.clone()))),
        _ => None,
    });
    let mut driver = open(sample, Place::Extensions, cx);
    driver.click(named);
    driver.press("enter");
    assert_eq!(driver.sent(), [], "Enter decides nothing");
    driver.click("Dismiss");
    let expected = Command::DismissProposal {
        digest: digest.clone(),
    };
    assert_eq!(driver.sent_once(), expected);
    driver.click("Install");
    assert_eq!(driver.sent_once(), Command::InstallProposal { digest });
    driver.settle();
    assert!(!driver.shows("Dismiss"), "it is settled");
    assert!(driver.shows(asks.label()), "its permissions are next");
}

#[gpui_kit::test]
fn a_panel_asks_again_for_a_button_and_another_project(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let files = plugin(&sample, "Workspace files");
    let projects = sample.snapshot.projects.clone();
    let mut driver = open(sample, Place::Extensions, cx);
    driver.click("extension:Workspace files");
    driver.click("Open Workspace overview");
    let asked = |project, event| Command::OpenPanel {
        extension: files.id.clone(),
        panel: files.panels[0].id.clone(),
        project,
        event,
    };
    let first = Some(projects[0].id);
    assert_eq!(driver.sent_once(), asked(first, None));
    driver.click("Show hidden entries");
    let element = "toggle-hidden".to_owned();
    assert_eq!(driver.sent_once(), asked(first, Some(UiEvent { element })));
    assert!(driver.shows("Hide hidden entries"));
    driver.click("Project");
    driver.click(format!("menu:{}", projects[1].name).leak());
    assert_eq!(driver.sent_once(), asked(Some(projects[1].id), None));
}

/// The user approves the text they were shown, by its digest.
#[gpui_kit::test]
fn a_skill_is_approved_as_it_was_read(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let project = sample.snapshot.projects[0].id;
    let digest_of = |command: &Command| match (sample.answers)(command) {
        Some(Reply::Skill(SkillText { digest, .. })) => Some(digest),
        other => panic!("{other:?}"),
    };
    let changed = digest_of(&Command::ReadSkill {
        name: "deploy".to_owned(),
    });
    let checklist = digest_of(&Command::ReadProjectSkill {
        project,
        name: "review-checklist".to_owned(),
    });
    let mut driver = open(sample, Place::Extensions, cx);
    driver.click("Skills");
    driver.click("skill:changelog");
    assert!(!driver.shows("Approve and enable"), "it is approved");
    driver.click("Turn off");
    let expected = Command::SetSkillEnabled {
        name: "changelog".to_owned(),
        enabled: false,
        digest: None,
    };
    assert_eq!(driver.sent_once(), expected);
    driver.press("escape");
    driver.settle();

    driver.click("skill:deploy");
    driver.click("file:scripts/setup.sh");
    assert_eq!(driver.sent(), [], "reading approves nothing");
    driver.click("Approve and enable");
    let expected = Command::SetSkillEnabled {
        name: "deploy".to_owned(),
        enabled: true,
        digest: changed,
    };
    assert_eq!(driver.sent_once(), expected);
    driver.press("escape");
    driver.settle();

    driver.click("skill:review-checklist");
    assert!(!driver.shows("Turn off"), "it is off");
    driver.click("Approve and enable");
    let expected = Command::SetProjectSkillEnabled {
        project,
        name: "review-checklist".to_owned(),
        enabled: true,
        digest: checklist,
    };
    assert_eq!(driver.sent_once(), expected);
}

#[gpui_kit::test]
fn a_servers_tools_are_allowed_one_by_one(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let mut servers = sample.snapshot.settings.mcp_servers.clone();
    let mut driver = open(sample, Place::Extensions, cx);
    driver.click("MCP servers");
    driver.click("Enable database");
    servers[1].enabled = true;
    assert_eq!(driver.saved_servers(), servers);
    let name = "tracker".to_owned();
    driver.click("more:tracker");
    driver.click("menu:Disconnect");
    let expected = Command::DisconnectMcpServer { name };
    assert_eq!(driver.sent_once(), expected);
    driver.click("server:tracker");
    driver.click("Policy for create_issue");
    driver.click("menu:Deny");
    let tools = &mut servers[0].tools;
    tools.insert("create_issue".to_owned(), ToolPolicy::Deny);
    assert_eq!(driver.saved_servers(), servers);
    driver.click("Policy for any other tool");
    driver.click("menu:Allow");
    servers[0].default_policy = ToolPolicy::Allow;
    assert_eq!(driver.saved_servers(), servers);
    driver.click("Remove…");
    assert_eq!(driver.sent(), [], "it asks first");
    driver.confirm();
    servers.remove(0);
    assert_eq!(driver.saved_servers(), servers);
}

#[gpui_kit::test]
fn a_server_is_set_up_and_edited_in_a_form(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let project = sample.snapshot.projects[1].clone();
    let mut servers = sample.snapshot.settings.mcp_servers.clone();
    answering(&mut sample, |command| {
        matches!(command, Command::SaveSettings(_)).then_some(Reply::Ok)
    });
    let mut driver = open(sample, Place::Extensions, cx);
    driver.click("MCP servers");
    driver.click("Add a server");
    driver.paste("notes");
    let (program, folder) = (format!("/opt/{}", words()), "/opt".to_owned());
    driver.click("Program");
    driver.paste(&program);
    driver.click("Installation folder");
    driver.paste(&folder);
    driver.click("Arguments");
    driver.paste("--stdio\n--quiet");
    driver.click("Environment");
    driver.paste("LEVEL");
    driver.click("Authority: Change its project");
    driver.click("Save");
    assert_eq!(driver.sent(), [], "which project, and what is LEVEL?");
    driver.click("Environment");
    driver.press("secondary-a");
    driver.paste("LEVEL=low");
    driver.click("Project");
    driver.click(format!("menu:{}", project.name).leak());
    driver.click("Time limit for a call, in seconds");
    driver.paste("90");
    driver.click("Save");
    let (read, write) = (Capability::ReadWorkspace, Capability::WriteWorkspace);
    let mut notes = McpServerConfig::local(
        "notes",
        &program,
        &folder,
        ["--stdio", "--quiet"].map(str::to_owned).into(),
        [read, write].into(),
        Some(project.id),
    );
    notes.env = [("LEVEL".to_owned(), "low".to_owned())].into();
    notes.timeout_seconds = Some(90);
    servers.push(notes);
    assert_eq!(driver.saved_servers(), servers);
    driver.settle();

    // An edit keeps what the form does not ask for.
    driver.press("escape");
    driver.settle();
    driver.click("server:tracker");
    driver.click("Edit…");
    driver.settle();
    driver.click("Key");
    driver.click("menu:None");
    driver.click("Save");
    let saved = driver.saved_servers().remove(0);
    let http = servers[0].http.as_mut().unwrap();
    http.credential = None;
    assert_eq!(saved, servers[0]);
    driver.settle();

    // Another address may be another server: what was allowed asks again.
    driver.press("escape");
    driver.settle();
    driver.click("server:tracker");
    driver.click("Edit…");
    driver.settle();
    driver.click("Address");
    driver.press("secondary-a");
    let url = format!("https://{}.example/mcp", words());
    driver.paste(&url);
    driver.click("Save");
    let saved = driver.saved_servers().remove(0);
    assert_eq!(saved.place(), url);
    assert!(servers[0].allows_tools() && !saved.allows_tools());
}

#[gpui_kit::test]
fn a_file_is_downloaded_under_the_name_its_address_has(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let active: Vec<_> = sample.snapshot.downloads.iter().collect();
    let running = active.iter().find(|it| it.state.is_active()).unwrap().id;
    let mut driver = open(sample, Place::Downloads, cx);
    driver.click("New download");
    let (file, digest) = (format!("{}.gguf", words()), words() + &words());
    let url = format!("https://example.org/{file}?download=true");
    driver.click("Address");
    driver.paste(&url);
    driver.click("Expected SHA-256");
    driver.paste(&digest[1..]);
    driver.click("Download");
    assert_eq!(driver.sent(), [], "a digit is missing");
    driver.press("secondary-a");
    driver.paste(&digest);
    driver.click("Save it in ~/models, for Joshua");
    driver.click("Download");
    let expected = Command::Download {
        url,
        name: file,
        sha256: Some(digest),
        models_directory: true,
    };
    assert_eq!(driver.sent_once(), expected);
    driver.press("escape");
    driver.settle();
    driver.snapshot(|snapshot| snapshot.downloads.retain(|it| it.id == running));
    driver.click("Cancel");
    assert_eq!(driver.sent_once(), Command::CancelDownload { id: running });
}

#[gpui_kit::test]
fn downloads_page_pauses_resumes_and_controls_multi_chunk_groups(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let running_standalone = sample
        .snapshot
        .downloads
        .iter()
        .find(|d| d.state == a206_core::DownloadState::Running && d.group.is_none())
        .unwrap()
        .id;
    let paused_standalone = sample
        .snapshot
        .downloads
        .iter()
        .find(|d| d.state == a206_core::DownloadState::Paused && d.group.is_none())
        .unwrap()
        .id;
    let group_id = sample
        .snapshot
        .downloads
        .iter()
        .find_map(|d| d.group_id())
        .unwrap();
    let all_downloads = sample.snapshot.downloads.clone();

    let mut driver = open(sample, Place::Downloads, cx);

    // Pause a standalone running download.
    driver.snapshot(|snapshot| snapshot.downloads.retain(|d| d.id == running_standalone));
    driver.click("Pause");
    assert_eq!(
        driver.sent_once(),
        Command::PauseDownload {
            id: running_standalone
        }
    );

    // Resume a standalone paused download.
    driver.snapshot(|snapshot| {
        snapshot.downloads = all_downloads
            .iter()
            .filter(|d| d.id == paused_standalone)
            .cloned()
            .collect();
    });
    driver.click("Resume");
    assert_eq!(
        driver.sent_once(),
        Command::ResumeDownload {
            id: paused_standalone
        }
    );

    // Multi-chunk group: expand parts, pause group, resume group, cancel group.
    driver.snapshot(|snapshot| {
        snapshot.downloads = all_downloads
            .iter()
            .filter(|d| d.group_id() == Some(group_id))
            .cloned()
            .collect();
    });
    assert!(driver.shows("Show parts"));
    driver.click("Show parts");
    assert!(driver.shows("Hide parts"));

    driver.click("Pause");
    assert_eq!(driver.sent_once(), Command::PauseDownloadGroup { group_id });

    driver.snapshot(|snapshot| {
        for d in &mut snapshot.downloads {
            if d.state.is_active() {
                d.state = a206_core::DownloadState::Paused;
            }
        }
    });
    driver.click("Resume");
    assert_eq!(
        driver.sent_once(),
        Command::ResumeDownloadGroup { group_id }
    );

    driver.click("Cancel");
    assert_eq!(
        driver.sent_once(),
        Command::CancelDownloadGroup { group_id }
    );
}
