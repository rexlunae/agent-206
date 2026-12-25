//! Commands & git, and the trust of projects: what is granted, trusted and
//! saved from each form.
use super::{Driver, answering, open, words};
use crate::places::{Place, Section};
use crate::sample::Sample;
use a206_core::folders::{FolderGrantDraft, FolderHolder};
use a206_core::{Command, ForgeApi, ForgeKind, GitCredential, Project, Reply};
use gpui_kit::TestAppContext;

const COMMANDS: Place = Place::Settings(Section::Tools);

/// The page on a gateway that takes what it is sent.
fn commands(mut sample: Sample, cx: &mut TestAppContext) -> Driver<'_> {
    answering(&mut sample, |command| {
        let taken = matches!(
            command,
            Command::SaveSettings(_)
                | Command::GrantFolder { .. }
                | Command::RevokeFolder { .. }
                | Command::SetWorkspaceTrust { .. }
        );
        taken.then_some(Reply::Ok)
    });
    open(sample, COMMANDS, cx)
}

impl Driver<'_> {
    /// The git accounts saved since the last call.
    fn saved_accounts(&mut self) -> Vec<GitCredential> {
        match self.sent_once() {
            Command::SaveSettings(settings) => settings.git_credentials,
            other => panic!("{other:?}"),
        }
    }
}

fn trust(path: &str, trusted: bool) -> Command {
    Command::SetWorkspaceTrust {
        path: path.to_owned(),
        trusted,
        note: None,
    }
}

#[gpui_kit::test]
fn a_folder_is_allowed_for_whom_and_how_long_the_user_says(cx: &mut TestAppContext) {
    let mut driver = commands(Sample::new(), cx);
    driver.click("Allow a folder…");
    driver.paste("~/scans");
    driver.click("Read and change");
    driver.click("How long");
    driver.click("menu:1 day");
    driver.click("Allow");
    let grant = FolderGrantDraft {
        path: "~/scans".into(),
        write: true,
        holder: FolderHolder::Conversations,
        seconds: Some(24 * 60 * 60),
    };
    assert_eq!(driver.sent_once(), Command::GrantFolder { grant });
    assert!(!driver.shows("Allow"), "the form closed");
}

#[gpui_kit::test]
fn a_folder_is_revoked_and_one_that_ended_is_gone(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let kept = sample.snapshot.settings.folder_grants[1].id;
    let mut driver = commands(sample, cx);
    assert!(driver.shows("folder:/home/me/Documents/reports"));
    driver.snapshot(|snapshot| snapshot.settings.folder_grants[0].expires_at = Some(1));
    assert!(!driver.shows("folder:/home/me/Documents/reports"));
    assert!(driver.shows("folder:/home/me/notes"));
    driver.click("Revoke");
    assert_eq!(driver.sent_once(), Command::RevokeFolder { id: kept });
}

#[gpui_kit::test]
fn trust_is_asked_for_and_taken_back_at_once(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let [trusted, restricted] = &sample.snapshot.projects[..] else {
        panic!("the sample has two projects");
    };
    let (trusted, restricted) = (trusted.clone(), restricted.clone());
    let mut driver = commands(sample, cx);
    driver.click("Trust Website");
    assert!(driver.sent().is_empty(), "it asks first");
    driver.confirm();
    assert_eq!(driver.sent_once(), trust(&restricted.root, true));
    driver.click("Trust agent-206");
    assert_eq!(driver.sent_once(), trust(&trusted.root, false));
}

#[gpui_kit::test]
fn a_restricted_project_says_so_until_it_is_trusted(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let project = sample.snapshot.projects[1].clone();
    let thread = sample
        .snapshot
        .threads
        .iter()
        .find(|thread| thread.project.is_none() && thread.parent.is_none());
    let id = thread.unwrap().id;
    let mut driver = commands(sample, cx);
    driver.snapshot(|snapshot| {
        let mut threads = snapshot.threads.iter_mut();
        threads.find(|thread| thread.id == id).unwrap().project = Some(project.id);
    });
    driver.go(Place::Chat(Some(id)));
    driver.click("Trust…");
    driver.confirm();
    assert!(driver.sent().contains(&trust(&project.root, true)));
    driver.snapshot(|snapshot| {
        let record = snapshot.settings.trusted_workspaces.values().next();
        let record = record.unwrap().clone();
        let trusted = &mut snapshot.settings.trusted_workspaces;
        trusted.insert(project.root.clone(), record);
    });
    assert!(!driver.shows("Trust…"));
}

#[gpui_kit::test]
fn a_new_project_is_trusted_only_when_that_is_ticked(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let made: Project = sample.snapshot.projects[1].clone();
    let answer = Project {
        root: format!("/home/me/{}", words().replace(' ', "-")),
        ..made
    };
    let created = answer.clone();
    answering(&mut sample, move |command| match command {
        Command::CreateProject { .. } => Some(Reply::Project(created.clone())),
        Command::SetWorkspaceTrust { .. } => Some(Reply::Ok),
        _ => None,
    });
    let mut driver = open(sample, Place::Projects, cx);
    for ticked in [false, true] {
        driver.click("New project");
        driver.paste("~/garden");
        if ticked {
            driver.click("Trust this folder");
        }
        driver.click("Create project");
        driver.settle();
        let sent = driver.sent();
        let trusts = sent.contains(&trust(&answer.root, true));
        assert_eq!(trusts, ticked, "{sent:?}");
    }
}

#[gpui_kit::test]
fn a_program_folder_is_added_once(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let known = sample.snapshot.settings.program_directories.clone();
    let mut driver = commands(sample, cx);
    driver.click("Add a folder…");
    driver.paste(&known[0].display().to_string());
    driver.click("Add");
    assert!(driver.sent().is_empty(), "it is there already");
    driver.click("Folder");
    driver.press("secondary-a");
    driver.paste("/opt/tools");
    driver.click("Add");
    let Command::SaveSettings(settings) = driver.sent_once() else {
        panic!("it is a setting");
    };
    let wanted = [known, vec!["/opt/tools".into()]].concat();
    assert_eq!(settings.program_directories, wanted);
}

#[gpui_kit::test]
fn a_forge_brings_its_address_and_user_name(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    sample.snapshot.settings.git_credentials.clear();
    let mut driver = commands(sample, cx);
    driver.click("Add an account…");
    driver.click("Key");
    // Only what the vault sends there can be its key.
    assert!(!driver.shows("menu:Search key"));
    driver.click("menu:GitHub token");
    driver.click("Add");
    let account = GitCredential {
        origin: "https://github.com".to_owned(),
        username: "x-access-token".to_owned(),
        credential: "github-token".to_owned(),
        forge: None,
    };
    assert_eq!(driver.saved_accounts(), [account]);
}

#[gpui_kit::test]
fn another_forge_says_what_its_pull_requests_speak(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    sample.snapshot.settings.git_credentials.clear();
    let mut driver = commands(sample, cx);
    driver.click("Add an account…");
    driver.click("Where");
    driver.click("menu:Another forge");
    driver.click("Address");
    // As it is copied from a browser.
    driver.paste("https://mcp.example.com/team/repository");
    driver.click("Key");
    driver.click("menu:Tracker token");
    driver.click("User name");
    let user = words().replace(' ', "-");
    driver.paste(&user);
    driver.click("Pull requests");
    driver.click("menu:Gitea or Forgejo");
    driver.click("Add");
    let account = GitCredential {
        origin: "https://mcp.example.com".to_owned(),
        username: user,
        credential: "tracker-token".to_owned(),
        forge: Some(ForgeApi {
            kind: ForgeKind::Gitea,
            api: "https://mcp.example.com/api/v1".to_owned(),
        }),
    };
    assert_eq!(driver.saved_accounts(), [account]);
}

#[gpui_kit::test]
fn a_server_over_ssh_takes_its_ssh_key(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    sample.snapshot.settings.git_credentials.clear();
    let mut driver = commands(sample, cx);
    driver.click("Add an account…");
    driver.click("Where");
    driver.click("menu:A server, over ssh");
    driver.click("Server");
    driver.paste("Git.example.com");
    driver.click("Key");
    assert!(!driver.shows("menu:Add a key…"));
    driver.click("menu:Deploy key");
    driver.click("Add");
    let account = GitCredential {
        origin: "ssh://git.example.com:22".to_owned(),
        username: "git".to_owned(),
        credential: "deploy-key".to_owned(),
        forge: None,
    };
    assert_eq!(driver.saved_accounts(), [account]);
}

#[gpui_kit::test]
fn an_address_has_one_account(cx: &mut TestAppContext) {
    let mut driver = commands(Sample::new(), cx);
    driver.click("Add an account…");
    driver.click("Key");
    driver.click("menu:GitHub token");
    driver.click("Add");
    assert!(driver.sent().is_empty(), "GitHub has its account");
    assert!(driver.shows("Add"), "the form stays to say so");
}
