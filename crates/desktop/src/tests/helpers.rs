//! A conversation's helpers: who they are, what they may use, and starting
//! one or a team.
use super::{Driver, answering, open};
use crate::chat::composer::TEXT_ATTACHMENT_LIMIT;
use crate::places::Place;
use crate::sample::{self, Sample};
use a206_core::{
    Capability, Command, ErrorKind, ErrorReport, Id, Mode, ModelKey, Reply, RunState, Snapshot,
    Thread,
};
use gpui_kit::TestAppContext;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;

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

#[gpui_kit::test]
fn a_task_the_gateway_refuses_waits_in_the_helpers_message_box(cx: &mut TestAppContext) {
    let (mut sample, finished, model, made) = sample();
    let mut helper = Thread::new(Id::new_v4().to_string(), Mode::Code);
    helper.id = made;
    helper.model = Some(model);
    let refuse = Rc::new(Cell::new(true));
    answering(&mut sample, move |command| match command {
        Command::Send { .. } if refuse.take() => Some(Reply::Error(ErrorReport::new(
            ErrorKind::Unavailable,
            Id::new_v4().to_string(),
        ))),
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    start(&mut driver);
    driver.paste("Read the logs");
    driver.click("Task");
    let task = Id::new_v4().to_string();
    driver.paste(&"x".repeat(TEXT_ATTACHMENT_LIMIT + 1));
    driver.click("Start");
    assert_eq!(driver.sent(), [], "no message may be that long");
    driver.press("secondary-a");
    driver.paste(&task);
    driver.click("Start");
    driver.settle();
    let sends = |driver: &mut Driver<'_>| -> Vec<(Id, String)> {
        let sent = driver.sent().into_iter();
        let sends = sent.filter_map(|command| match command {
            Command::Send { thread, text, .. } => Some((thread, text)),
            _ => None,
        });
        sends.collect()
    };
    assert_eq!(sends(&mut driver), [(made, task.clone())]);
    driver.snapshot(|snapshot| snapshot.threads.push(helper));
    driver.click("Message");
    driver.press("enter");
    assert_eq!(sends(&mut driver), [(made, task)], "it is sent again");
}

/// The sample with a second provider that has a model named like the one its
/// helpers may use, and that twin. The team's coordinator and reviewer name
/// that model, on the connection given, if `coordinator` and `reviewer` do.
fn twins(
    coordinator: Option<Option<&str>>,
    reviewer: Option<Option<&str>>,
) -> (Sample, Id, ModelKey, String) {
    let (mut sample, finished, model, _) = sample();
    let mut twin = sample.snapshot.catalogs[1].models[0].clone();
    twin.key.model = model.model.clone();
    twin.name = Id::new_v4().simple().to_string();
    let (key, name) = (twin.key.clone(), twin.name.clone());
    sample.snapshot.catalogs[1].models.push(twin);
    let catalogs = sample.snapshot.catalogs.clone();
    let Some(Reply::AgentProfiles(mut profiles)) = (sample.answers)(&Command::AgentProfiles) else {
        panic!("no profiles");
    };
    for (id, names) in [("builder", coordinator), ("reviewer", reviewer)] {
        let Some(connection) = names else { continue };
        let mut of = profiles.profiles.iter_mut();
        let profile = of.find(|profile| profile.id == id).unwrap();
        profile.model = Some(model.model.clone());
        profile.connection = connection.map(str::to_owned);
    }
    answering(&mut sample, move |command| match command {
        Command::AgentProfiles => Some(Reply::AgentProfiles(profiles.clone())),
        Command::RefreshCatalog { provider } => {
            let catalog = catalogs.iter().find(|c| c.provider == *provider)?;
            Some(Reply::Catalog(catalog.clone()))
        }
        _ => None,
    });
    (sample, finished, key, name)
}

#[gpui_kit::test]
fn a_team_says_which_member_could_not_start_and_starts_without_it(cx: &mut TestAppContext) {
    let (sample, finished, twin, name) = twins(None, Some(None));
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    start(&mut driver);
    driver.paste("Ship it");
    driver.click("Works as");
    driver.click("menu:Team: Release crew");
    assert!(!driver.shows("stuck:Reviewer"), "one provider is allowed");
    // The coordinator on the other provider leaves the reviewer two.
    driver.click("Provider");
    driver.click("menu:Work account");
    driver.click("Model");
    driver.paste(&name);
    driver.press("enter");
    driver.settle();
    driver.sent();
    assert!(driver.shows("stuck:Reviewer"));
    // The coordinator needs none of them to start.
    driver.click("Start");
    let sent = driver.sent();
    let [
        Command::SetSubagentModel {
            model: allowed,
            allowed: true,
            ..
        },
        Command::StartTeam { model, .. },
        ..,
    ] = &sent[..]
    else {
        panic!("no team: {sent:?}");
    };
    assert_eq!((allowed, model), (&twin, &twin));
}

#[gpui_kit::test]
fn a_team_does_not_start_without_its_coordinator(cx: &mut TestAppContext) {
    // The reviewer brings the twin, so the coordinator's model is one of two.
    let (sample, finished, ..) = twins(Some(None), Some(Some("Work account")));
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    start(&mut driver);
    driver.paste("Ship it");
    driver.click("Works as");
    driver.click("menu:Team: Release crew");
    assert!(driver.shows("stuck:Builder"));
    assert!(!driver.shows("stuck:Reviewer"));
    driver.click("Start");
    assert_eq!(driver.sent(), [], "the gateway would refuse it");
}

#[gpui_kit::test]
fn a_helper_is_offered_no_more_than_the_agent_it_works_as_may_hold(cx: &mut TestAppContext) {
    let (mut sample, finished, ..) = sample();
    let agent = sample::agents::staffed(&sample.snapshot);
    thread(&mut sample.snapshot, finished).agent = agent;
    let agents = (sample.answers)(&Command::Agents);
    let Some(Reply::Agents(mut agents)) = agents else {
        panic!("no agents");
    };
    let ivo = agents.agents.iter_mut().find(|agent| agent.id == "ivo");
    ivo.unwrap().capabilities = Some([Capability::ReadWorkspace].into());
    answering(&mut sample, move |command| match command {
        Command::Agents => Some(Reply::Agents(agents.clone())),
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    start(&mut driver);
    assert!(driver.shows("May use: Edit project files"));
    driver.paste("Release it");
    driver.click("Works as");
    driver.click("menu:Ivo");
    assert!(driver.shows("May use: Read project files"));
    assert!(!driver.shows("May use: Edit project files"));
}
