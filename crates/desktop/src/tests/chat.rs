//! Conversations as a whole: the list, and what can be done to one.
use super::{open, words};
use crate::places::Place;
use crate::sample::Sample;
use a206_core::threads::Clearable;
use a206_core::{Command, Id, Reply, Role, Thread};
use gpui_kit::{Modifiers, MouseButton, TestAppContext};
use std::rc::Rc;

/// The sample with one conversation in it, titled `title`.
fn one(title: &str) -> (Sample, Id) {
    let mut sample = Sample::new();
    let id = sample.finished;
    sample.snapshot.threads.retain(|thread| thread.id == id);
    sample.snapshot.settings.pinned_threads.clear();
    title.clone_into(&mut sample.snapshot.threads[0].title);
    (sample, id)
}

fn annotated(sent: &[Command]) -> (Option<bool>, Option<bool>) {
    match sent {
        [
            Command::UpdateThreadAnnotations {
                starred, archived, ..
            },
        ] => (*starred, *archived),
        other => panic!("{other:?}"),
    }
}

#[gpui_kit::test]
fn a_conversation_is_starred_and_archived_from_its_row(cx: &mut TestAppContext) {
    let (sample, id) = one("Plan");
    let mut driver = open(sample, Place::Chat(Some(id)), cx);
    let pick = |driver: &mut super::Driver, label| {
        let row = driver.cx.debug_bounds("conversation:Plan").unwrap();
        let (right, none) = (MouseButton::Right, Modifiers::none());
        driver.cx.simulate_mouse_down(row.center(), right, none);
        driver.cx.simulate_mouse_up(row.center(), right, none);
        driver.draw();
        driver.click(label);
        driver.sent()
    };
    assert_eq!(
        annotated(&pick(&mut driver, "menu:Star")),
        (Some(true), None)
    );
    assert_eq!(
        annotated(&pick(&mut driver, "menu:Archive")),
        (None, Some(true))
    );
    driver.snapshot(|snapshot| {
        let of = &mut snapshot.threads[0].annotations;
        (of.starred, of.archived) = (true, true);
    });
    assert!(
        !driver.shows("conversation:Plan"),
        "archived ones are aside"
    );
    driver.click("Show");
    driver.click("menu:Archived");
    assert_eq!(
        annotated(&pick(&mut driver, "menu:Take out of the archive")),
        (None, Some(false))
    );
    assert_eq!(
        annotated(&pick(&mut driver, "menu:Remove star")),
        (Some(false), None)
    );
}

#[gpui_kit::test]
fn a_group_and_tags_are_written_or_picked(cx: &mut TestAppContext) {
    let (mut sample, id) = one("Plan");
    let mut other = sample.snapshot.threads[0].clone();
    other.id = Id::new_v4();
    other.annotations.group_id = Some("Release".to_owned());
    other.annotations.tags = vec!["docs".to_owned()];
    sample.snapshot.threads[0].annotations = Default::default();
    sample.snapshot.threads.push(other);
    let mut driver = open(sample, Place::Chat(Some(id)), cx);
    driver.click("More");
    driver.click("menu:Group and tags…");
    driver.click("group:Release");
    driver.click("Tags");
    driver.cx.simulate_input("ui, ui");
    driver.draw();
    driver.click("tag:docs");
    driver.click("Save");
    let sent = driver.sent();
    let [
        Command::UpdateThreadAnnotations {
            thread,
            tags,
            group_id,
            ..
        },
    ] = &sent[..]
    else {
        panic!("{sent:?}");
    };
    assert_eq!(*thread, id);
    assert_eq!(*tags, Some(vec!["docs".to_owned(), "ui".to_owned()]));
    assert_eq!(*group_id, Clearable::Set("Release".to_owned()));
}

#[gpui_kit::test]
fn a_tag_with_a_comma_stays_one_until_it_is_taken_off(cx: &mut TestAppContext) {
    let (mut sample, id) = one("Plan");
    sample.snapshot.threads[0].annotations.tags =
        vec!["design, review".to_owned(), "ui".to_owned()];
    let mut driver = open(sample, Place::Chat(Some(id)), cx);
    let saved = |driver: &mut super::Driver, act: fn(&mut super::Driver)| {
        driver.click("More");
        driver.click("menu:Group and tags…");
        act(driver);
        driver.click("Save");
        let mut sent = driver.sent();
        driver.cx.simulate_keystrokes("escape");
        driver.draw();
        match sent.pop() {
            Some(Command::UpdateThreadAnnotations { tags, .. }) => tags,
            other => panic!("{other:?}"),
        }
    };
    let group = |driver: &mut super::Driver| driver.cx.simulate_input("Release");
    assert_eq!(saved(&mut driver, group), None, "the tags did not change");
    let untag = |driver: &mut super::Driver| driver.click("untag:ui");
    assert_eq!(
        saved(&mut driver, untag),
        Some(vec!["design, review".to_owned()])
    );
}

#[gpui_kit::test]
fn a_summary_and_a_reply_of_tool_calls_can_be_forked_from(cx: &mut TestAppContext) {
    for role in [Role::System, Role::Assistant] {
        let (mut sample, id) = one("Plan");
        let messages = &mut sample.snapshot.threads[0].messages;
        messages.truncate(1);
        messages[0].role = role.clone();
        messages[0].timing = None;
        messages[0].reasoning = words();
        if role == Role::Assistant {
            messages[0].text.clear();
        }
        let message = messages[0].id;
        let mut driver = open(sample, Place::Chat(Some(id)), cx);
        assert!(!driver.shows("Fork from here"));
        let row = driver.cx.debug_bounds("message").unwrap();
        driver
            .cx
            .simulate_mouse_move(row.center(), None, Modifiers::none());
        driver.draw();
        driver.click("Fork from here");
        let sent = driver.sent();
        assert!(
            matches!(&sent[..], [Command::ForkThread { up_to_message, .. }]
                if *up_to_message == Some(message)),
            "{role:?}: {sent:?}"
        );
    }
}

#[gpui_kit::test]
fn a_fork_opens_with_the_messages_up_to_the_one_it_starts_from(cx: &mut TestAppContext) {
    let (mut sample, id) = one("Plan");
    let mut fork: Thread = sample.snapshot.threads[0].clone();
    let message = fork.messages[0].id;
    fork.id = Id::new_v4();
    let forked = fork.id;
    sample.answers = Rc::new(move |command| match command {
        Command::ForkThread { .. } => Some(Reply::Thread(Box::new(fork.clone()))),
        _ => None,
    });
    let mut driver = open(sample, Place::Chat(Some(id)), cx);
    // The buttons show once the pointer is over the message.
    assert!(!driver.shows("Fork from here"));
    let under = driver.cx.debug_bounds("under a message").unwrap();
    driver
        .cx
        .simulate_mouse_move(under.center(), None, Modifiers::none());
    driver.draw();
    driver.click("Fork from here");
    let sent = driver.sent();
    assert!(
        matches!(&sent[..], [Command::ForkThread { source, up_to_message, .. }]
            if *source == id && *up_to_message == Some(message)),
        "{sent:?}"
    );
    let place = driver
        .workspace
        .read_with(driver.cx, |workspace, _| workspace.place);
    assert_eq!(place, Place::Chat(Some(forked)));
}

#[gpui_kit::test]
fn a_conversation_is_deleted_only_once_that_is_confirmed(cx: &mut TestAppContext) {
    let (sample, id) = one("Plan");
    let mut driver = open(sample, Place::Chat(Some(id)), cx);
    driver.click("More");
    driver.click("menu:Delete…");
    // Enter keeps it: what cannot be taken back is not the default.
    driver.key("enter");
    assert_eq!(driver.sent(), []);
    driver.settle();
    driver.click("More");
    driver.click("menu:Delete…");
    driver.cx.simulate_keystrokes("tab");
    driver.key("enter");
    assert_eq!(driver.sent(), [Command::DeleteThread { thread: id }]);
}
