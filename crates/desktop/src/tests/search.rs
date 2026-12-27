//! Search, the menus, the shortcuts, and Get started.
use super::*;
use a206_core::{MessageHit, Reply, Role};
use std::time::Duration;

fn place(driver: &mut Driver) -> Place {
    driver.workspace.read_with(driver.cx, |w, _| w.place)
}

/// Search for `query`, and let the messages be read.
fn search(driver: &mut Driver, query: &str) {
    driver.press("secondary-k");
    driver.paste(query);
    driver
        .cx
        .executor()
        .advance_clock(Duration::from_millis(200));
    driver.draw();
}

#[gpui_kit::test]
fn a_page_opens_by_a_few_letters_of_its_name(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Home, cx);
    search(&mut driver, "downl");
    driver.press("enter");
    assert_eq!(place(&mut driver), Place::Downloads);
    // The button in the title bar opens the same.
    driver.settle();
    driver.click("Open search");
    driver.paste("appearance");
    driver.press("enter");
    assert_eq!(place(&mut driver), Place::Settings(Section::Appearance));
}

#[gpui_kit::test]
fn settings_opened_from_their_list_are_where_the_window_is(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Settings(Section::General), cx);
    driver.click("settings-Appearance");
    driver.settle();
    assert_eq!(place(&mut driver), Place::Settings(Section::Appearance));
    // So the one left can be searched for.
    search(&mut driver, "general");
    driver.press("enter");
    assert_eq!(place(&mut driver), Place::Settings(Section::General));
}

#[gpui_kit::test]
fn a_message_that_is_found_is_shown_where_it_was_said(cx: &mut TestAppContext) {
    let mut sample = Sample::new();
    let finished = sample.finished;
    let threads = &sample.snapshot.threads;
    let thread = threads.iter().find(|t| t.id == finished).unwrap();
    let (query, message) = (words(), thread.messages[0].id);
    let hit = MessageHit {
        thread: finished,
        title: thread.title.clone(),
        message,
        role: Role::User,
        at: thread.messages[0].at,
        before: String::new(),
        matched: query.clone(),
        after: String::new(),
    };
    let asked = query.clone();
    answering(&mut sample, move |command| match command {
        Command::SearchMessages { query, .. } if *query == asked => {
            Some(Reply::Messages(vec![hit.clone()]))
        }
        _ => None,
    });
    let mut driver = open(sample, Place::Home, cx);
    search(&mut driver, &query);
    driver.press("enter");
    assert_eq!(place(&mut driver), Place::Chat(Some(finished)));
    let shown = driver.workspace.read_with(driver.cx, |w, cx| w.found(cx));
    assert_eq!(shown, Some(message));
    // Reading is no change.
    assert_eq!(driver.sent(), vec![]);
}

#[gpui_kit::test]
fn what_the_open_conversation_allows_is_offered(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let approving = sample.approving;
    let mut driver = open(sample, Place::Chat(Some(approving)), cx);
    search(&mut driver, "stop the reply");
    driver.press("enter");
    let stops = Command::CancelRun { thread: approving };
    assert_eq!(driver.sent(), vec![stops]);
    driver.settle();
    // Away from it there is nothing to stop.
    driver.go(Place::Home);
    search(&mut driver, "stop the reply");
    assert!(!driver.shows("found:Stop the reply"));
}

#[gpui_kit::test]
fn a_shortcut_works_from_a_field_but_not_under_a_dialog(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let finished = sample.finished;
    let mut driver = open(sample, Place::Chat(Some(finished)), cx);
    search(&mut driver, "home");
    assert!(driver.shows("found:Home"));
    driver.press("secondary-n");
    assert_eq!(driver.sent(), vec![]);
    // Escape closes it at once, whatever is typed.
    driver.press("escape");
    driver.settle();
    driver.press("secondary-n");
    assert!(matches!(driver.sent_once(), Command::CreateThread { .. }));
}

#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn the_menu_holds_what_the_menu_bar_has_elsewhere(cx: &mut TestAppContext) {
    let mut driver = open(Sample::new(), Place::Home, cx);
    driver.click("Menu");
    driver.click("menu:About Agent 206");
    assert!(driver.shows("about"));
    driver.press("escape");
    driver.settle();
    let wide = driver.cx.debug_bounds("sidebar").unwrap().size.width;
    driver.click("Menu");
    driver.click("menu:Collapse sidebar");
    let narrow = driver.cx.debug_bounds("sidebar").unwrap().size.width;
    assert!(narrow < wide);
}

/// A gateway that was just set up.
fn empty() -> Sample {
    let mut sample = Sample::new();
    let snapshot = &mut sample.snapshot;
    snapshot.settings.providers.clear();
    snapshot.settings.backends.clear();
    snapshot.catalogs.clear();
    snapshot.threads.clear();
    sample
}

#[gpui_kit::test]
fn a_new_gateway_shows_what_it_needs_once(cx: &mut TestAppContext) {
    let mut driver = open(empty(), Place::Downloads, cx);
    driver.gateway.update(driver.cx, |_, cx| cx.notify());
    driver.draw();
    assert!(driver.shows("Not now"));
    assert!(driver.shows("Add a provider…"));
    // There is nothing to answer a chat yet.
    assert!(!driver.shows("New chat"));
    driver.click("Not now");
    driver.settle();
    driver.gateway.update(driver.cx, |_, cx| cx.notify());
    driver.settle();
    assert!(!driver.shows("Not now"));
}

#[gpui_kit::test]
fn enter_goes_on_with_the_first_open_step(cx: &mut TestAppContext) {
    let whole = Sample::new();
    let (settings, catalogs) = (whole.snapshot.settings, whole.snapshot.catalogs);
    let mut driver = open(empty(), Place::Downloads, cx);
    driver.gateway.update(driver.cx, |_, cx| cx.notify());
    driver.draw();
    // A provider was added, by whichever way.
    driver.snapshot(|snapshot| {
        snapshot.settings = settings;
        snapshot.catalogs = catalogs;
    });
    assert!(!driver.shows("Add a provider…"));
    assert!(driver.shows("New chat"));
    driver.press("enter");
    assert!(matches!(driver.sent_once(), Command::CreateThread { .. }));
}
