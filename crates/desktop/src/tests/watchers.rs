//! Messenger notices, from the ticket, the agent or the project they are
//! about.
use super::open;
use crate::places::Place;
use crate::sample::Sample;
use a206_core::watchers::{WatchEvent, WatchScope, WatcherDraft};
use a206_core::{Command, Reply};
use gpui_kit::TestAppContext;
use std::collections::BTreeSet;

/// A sample with one place to post to.
fn one_messenger() -> Sample {
    let mut sample = Sample::new();
    let messengers = &mut sample.snapshot.settings.messengers;
    messengers.retain(|messenger| messenger.name == "releases");
    sample
}

#[gpui_kit::test]
fn a_projects_notices_are_added_and_removed(cx: &mut TestAppContext) {
    let sample = one_messenger();
    let project = sample.snapshot.projects[0].id;
    let Some(Reply::Watchers(watchers)) = (sample.answers)(&Command::Watchers) else {
        panic!("no watchers");
    };
    let mut driver = open(sample, Place::Work(None), cx);
    driver.click("More");
    driver.click("menu:Messenger notices…");
    driver.click("when: Closed");
    driver.click("when: Review requested");
    driver.click("Add notice");
    // The one place there is to post to is chosen.
    let draft = WatcherDraft {
        scope: WatchScope::Project(project),
        destination: "releases".to_owned(),
        events: BTreeSet::from([WatchEvent::WaitingOnUser, WatchEvent::Failed]),
    };
    assert_eq!(driver.sent_once(), Command::AddWatcher { draft });
    driver.click("Remove");
    let id = watchers[0].id;
    assert_eq!(driver.sent_once(), Command::RemoveWatcher { id });
    driver.click("when: Waiting on you");
    driver.click("when: Failed");
    driver.click("Add notice");
    assert_eq!(driver.sent(), [], "there is nothing to tell of");
}

#[gpui_kit::test]
fn a_ticket_also_tells_of_its_projects_notices(cx: &mut TestAppContext) {
    let mut driver = open(one_messenger(), Place::Work(None), cx);
    driver.click("ticket:A206-6");
    driver.click("More");
    driver.click("menu:Messenger notices…");
    assert!(!driver.shows("Remove"), "those are the project's");
    driver.click("Add notice");
    let Command::AddWatcher { draft } = driver.sent_once() else {
        panic!("nothing was added");
    };
    assert!(matches!(draft.scope, WatchScope::Ticket(_)));
    assert_eq!(draft.events, WatchEvent::ALL.into());
}
