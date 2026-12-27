//! A conversation's helpers: who they are, what they may use, and starting
//! one or a team.
use super::{Driver, answering, open};
use crate::places::Place;
use crate::sample::{self, Sample};
use a206_core::{Capability, Command, Id, Mode, ModelKey, Reply, RunState, Snapshot, Thread};
use gpui_kit::TestAppContext;
use std::collections::BTreeSet;

fn thread(snapshot: &mut Snapshot, id: Id) -> &mut Thread {
    let mut threads = snapshot.threads.iter_mut();
    threads.find(|thread| thread.id == id).unwrap()
}

/// The sample with its finished conversation, whose helpers may use the first
/// of the listed models, and a gateway that makes the conversation `made`.
fn sample() -> (Sample, Id, ModelKey, Id) {
    let mut sample = Sample::new();
    let (finished, model) = (
        sample.finished,
        sample.snapshot.catalogs[0].models[0].key.clone(),
    );
    let parent = thread(&mut sample.snapshot, finished);
    parent.mode = Mode::Code;
    parent.grant.capabilities = [
        Capability::ReadWorkspace,
        Capability::WriteWorkspace,
        Capability::SpawnAgent,
    ]
    .into();
    parent.subagent_models = [model.clone()].into();
    let made = Thread::new(Id::new_v4().to_string(), Mode::Code);
    let id = made.id;
    answering(&mut sample, move |command| match command {
        Command::CreateSubagent { .. }
        | Command::CreateProfileSubagent { .. }
        | Command::CreateHelper { .. }
        | Command::StartTeam { .. } => Some(Reply::Thread(Box::new(made.clone()))),
        Command::SetSubagentModel { .. } | Command::Send { .. } => Some(Reply::Ok),
        _ => None,
    });
    (sample, finished, model, id)
}

/// Open the dialog from the conversation's own menu.
fn start(driver: &mut Driver<'_>) {
    driver.click("More");
    driver.click("menu:Start a helper…");
    driver.settle();
    driver.sent();
}

#[gpui_kit::test]
fn a_helper_starts_with_its_task_and_no_more_than_its_parent_has(cx: &mut TestAppContext) {
    let (sample, finished, model, made) = sample();
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    start(&mut driver);
    driver.press("enter");
    assert_eq!(driver.sent(), [], "it has no title");
    driver.paste("Read the logs");
    assert!(!driver.shows("May use: Use vault credentials"));
    driver.click("May use: Edit project files");
    driver.click("Task");
    driver.paste("Find the first failure.");
    driver.click("Start");
    let sent = driver.sent();
    let [
        Command::CreateSubagent {
            parent,
            title,
            mode: Mode::Code,
            model: used,
            requested,
        },
        Command::Send { thread, text, .. },
        ..,
    ] = &sent[..]
    else {
        panic!("{sent:?}");
    };
    assert_eq!((*parent, title.as_str()), (finished, "Read the logs"));
    assert_eq!(used, &model);
    assert!(!requested.contains(&Capability::WriteWorkspace));
    assert!(requested.contains(&Capability::ReadWorkspace));
    assert_eq!((*thread, text.as_str()), (made, "Find the first failure."));
    let place = driver.workspace.read_with(driver.cx, |app, _| app.place);
    assert_eq!(place, Place::Chat(Some(made)));
}

#[gpui_kit::test]
fn a_team_starts_from_its_coordinator_and_a_profile_limits_a_helper(cx: &mut TestAppContext) {
    let (sample, finished, model, _) = sample();
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    start(&mut driver);
    driver.paste("Ship it");
    driver.click("Works as");
    driver.click("menu:Reviewer");
    // Its profile says the mode, and allows reading only.
    assert!(!driver.shows("Mode"));
    assert!(driver.shows("May use: Read project files"));
    assert!(!driver.shows("May use: Edit project files"));
    driver.click("Works as");
    driver.click("menu:Team: Release crew");
    driver.click("Start");
    let Command::StartTeam {
        parent,
        team,
        mode: Mode::Code,
        model: used,
        requested,
        ..
    } = driver.sent_once()
    else {
        panic!("no team");
    };
    assert_eq!((parent, team.as_str(), used), (finished, "release", model));
    assert_eq!(
        requested,
        BTreeSet::from([
            Capability::ReadWorkspace,
            Capability::WriteWorkspace,
            Capability::SpawnAgent,
        ])
    );
}

#[gpui_kit::test]
fn an_agents_helper_works_as_it_or_as_one_it_hands_tickets_to(cx: &mut TestAppContext) {
    let (mut sample, finished, ..) = sample();
    let agent = sample::agents::staffed(&sample.snapshot);
    thread(&mut sample.snapshot, finished).agent = agent;
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    start(&mut driver);
    driver.paste("Build it");
    driver.click("Start");
    let sent = driver.sent_once();
    assert!(
        matches!(&sent, Command::CreateHelper { borrow: None, .. }),
        "{sent:?}"
    );
    driver.go(Place::Chat(Some(finished)));
    start(&mut driver);
    driver.paste("Release it");
    driver.click("Works as");
    driver.click("menu:Ivo");
    driver.click("Start");
    let sent = driver.sent_once();
    assert!(
        matches!(&sent, Command::CreateHelper { borrow: Some(id), .. } if id == "ivo"),
        "{sent:?}"
    );
    // One that starts no helpers does not offer to.
    driver.snapshot(|snapshot| {
        let capabilities = &mut thread(snapshot, finished).grant.capabilities;
        capabilities.remove(&Capability::SpawnAgent);
    });
    driver.go(Place::Chat(Some(finished)));
    driver.click("More");
    assert!(driver.shows("menu:Details…"));
    assert!(!driver.shows("menu:Start a helper…"));
}

#[gpui_kit::test]
fn a_model_no_helper_may_use_yet_is_allowed_as_one_starts(cx: &mut TestAppContext) {
    let (mut sample, finished, model, _) = sample();
    let parent = thread(&mut sample.snapshot, finished);
    parent.subagent_models.clear();
    parent.model = Some(model.clone());
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    start(&mut driver);
    driver.paste("Look around");
    driver.click("Start");
    let sent = driver.sent();
    let allows = Command::SetSubagentModel {
        id: finished,
        model,
        allowed: true,
    };
    assert_eq!(sent.first(), Some(&allows));
    assert!(matches!(sent.get(1), Some(Command::CreateSubagent { .. })));
}

#[gpui_kit::test]
fn the_details_list_helpers_and_the_models_they_may_use(cx: &mut TestAppContext) {
    let (mut sample, finished, model, _) = sample();
    let mut helper = Thread::new("Read the logs".to_owned(), Mode::Plan);
    helper.parent = Some(finished);
    helper.state = RunState::Complete;
    helper.grant.capabilities = [Capability::ReadWorkspace].into();
    let mut below = Thread::new("Count them".to_owned(), Mode::Plan);
    below.parent = Some(helper.id);
    let id = helper.id;
    sample.snapshot.threads.extend([helper, below]);
    let name = crate::chat::composer::model_label(&model, &sample.snapshot);
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    driver.click("More");
    driver.click("menu:Details…");
    driver.sent();
    assert!(driver.shows("helper:Read the logs"));
    assert!(driver.shows("helper:Count them"));
    driver.click(format!("Remove {name}").leak());
    assert_eq!(
        driver.sent_once(),
        Command::SetSubagentModel {
            id: finished,
            model,
            allowed: false,
        }
    );
    driver.click("helper:Read the logs");
    let place = driver.workspace.read_with(driver.cx, |app, _| app.place);
    assert_eq!(place, Place::Chat(Some(id)));
}
